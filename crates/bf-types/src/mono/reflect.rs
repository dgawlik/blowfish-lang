//! Stage 3 expansion of structural reflection operations into ordinary typed HIR.
//!
//! Reflection is lowered during monomorphization, after generic type, const, and row
//! substitutions have resolved every target and operand to a concrete [`HirType`].
//! Expanding all reflection constructs here ensures that borrow analysis, Perceus RC
//! insertion, and native backends only ever see standard typed HIR nodes.
//!
//! # Supported Operation Families
//!
//! - **Static type queries** (`Kind`, `Arity`, `FieldCount`, `FieldNames`, `TagNames`):
//!   folded directly into string literals, `usize` lengths, or freshly built `Vec<Str>`
//!   values without requiring a runtime operand.
//! - **Shape dispatch and interface hooks** (`Dispatch`): selects a local `via`/`lift`
//!   interface method for nominal types when available, or falls back to a visitor keyed
//!   by shape name (with special handling for `empty_array` and `otherwise`).
//! - **Product reflection** (`Field`, `Map`, `Build`, `Fold`): reads, maps, constructs,
//!   or folds over transparent records and tuples in canonical layout order.
//! - **Sum and newtype reflection** (`VisitVariant`, `BuildVariant`, `VisitInner`,
//!   `BuildInner`): emits concrete `match` expressions or nominal wrap/unwrap operations.
//!
//! # Key Invariants
//!
//! - Visitor functions and `via`/`lift` interfaces are resolved strictly in the module
//!   where the reflection expression appears (`tc.cur_module_id`), never in the caller.
//! - Generated direct calls enforce exact concrete parameter and return layouts rather
//!   than relying on row unification alone.
//! - All reflection errors are reported under diagnostic code `"E_META"` and recover
//!   with a dummy `UnitLit` expression so compilation can continue.

use super::*;
use crate::Reflection as R;
use bf_hir::{HirExprKind as E, HirType as T};

/// Constructs a [`HirExpr`] node with the given expression kind, concrete type, and span.
fn expr(kind: E, ty: T, span: Span) -> HirExpr {
    HirExpr { kind, ty, span }
}

/// Emits a `usize` literal used for field indices, collection capacities, and arities.
fn length(n: usize, span: Span) -> HirExpr {
    expr(E::UintLit(n as u128), T::Int(IntKind::Usize), span)
}

/// Shared caller context threaded through the lowering of a single reflection site.
struct Site {
    /// Current monomorphization recursion depth, incremented when enqueueing visitors.
    depth: usize,
    /// Origin source span preserved across nested reflection specializations for diagnostics.
    span: Span,
    /// Return type of the enclosing context, used as the forwarding contract for an
    /// explicit `?` ([`HirExprKind::Try`]) in the caller.
    ret: T,
}

impl Site {
    /// Builds the expected return type for a fallible visitor producing `value` on success.
    ///
    /// Clones `self.ret` (expected to be a result-like `Variant`) and overwrites its `"Ok"`
    /// payload with `[value]`. Falls back to `T::Unit` if `self.ret` is not a variant type.
    fn result(&self, value: T) -> T {
        let T::Variant(mut arms) = self.ret.clone() else {
            return T::Unit;
        };
        arms.insert("Ok".into(), vec![value]);
        T::Variant(arms)
    }
}

/// Wraps a sequence of statements and a tail value into a typed [`HirBlock`] expression.
fn block(stmts: Vec<HirStmt>, value: HirExpr, span: Span) -> HirExpr {
    let ty = value.ty.clone();
    expr(
        E::Block(HirBlock {
            stmts,
            tail: Some(Box::new(value)),
            ty: ty.clone(),
            span,
        }),
        ty,
        span,
    )
}

/// Wraps a fallible visitor `call` in [`HirExprKind::Try`], yielding `ok` on success and
/// propagating errors to the enclosing function return type `ret`.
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
    /// Emits a block that builds a `Vec<elem>` from `items` in layout order.
    ///
    /// Shared by `FieldNames`, `TagNames`, and product `Map` projection. Pre-allocating
    /// exact capacity once and pushing into a single local keeps the vector unique
    /// throughout construction for Perceus RC and reuse analysis.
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

    /// Returns the tag-to-payload map for a structural variant or non-opaque nominal ADT.
    ///
    /// Opaque ADTs and non-variant types return `None` so callers can emit an `E_META` error.
    fn variant_arms<'a>(&'a self, ty: &'a T) -> Option<&'a BTreeMap<String, Vec<T>>> {
        match ty {
            T::Variant(arms) => Some(arms),
            T::Nominal(n) => {
                let def = &self.type_defs[n.id.0 as usize];
                match &def.kind {
                    HirTypeDefKind::Adt { arms } if !def.is_opaque => Some(arms),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Resolves, validates, specializes, and emits a direct call to a reflection visitor.
    ///
    /// Visitors are resolved strictly within `self.tc.cur_module_id`. The signature must
    /// be a pure, non-closure function with no associated type or row variables, at most
    /// one type parameter bound to `generic`, and a const-generic length parameter if and
    /// only if `array_len` is `Some`. Row unification alone cannot guarantee an exact
    /// generated ABI, so every finalized parameter and return type is compared for equality.
    ///
    /// # Side Effects
    ///
    /// Enqueues the specialized callee, preserves the originating user span in
    /// `self.reflection_origins` (via `or_insert` so nested expansions keep the outermost
    /// call site), and records the call-graph edge for effect propagation. Emits `E_META`
    /// and returns `UnitLit` on resolution or signature failure.
    fn visitor_call(
        &mut self,
        name: &str,
        generic: &T,
        args: Vec<HirExpr>,
        ret: T,
        array_len: Option<usize>,
        site: &Site,
    ) -> HirExpr {
        let (depth, span) = (site.depth, site.span);
        let key = (self.tc.cur_module_id, name.to_owned());
        let Some(&[id]) = self.tc.fn_by_mod_name.get(&key).map(Vec::as_slice) else {
            self.tc.diags.error(
                "E_META",
                format!("missing reflection visitor '{name}'"),
                span,
            );
            return expr(E::UnitLit, T::Unit, span);
        };
        let idx = id.0 as usize;
        let sig = self.tc.fn_sigs[idx].clone();
        let mut sub = MonoSubst::default();
        if let [var] = sig.scheme.type_vars.as_slice() {
            sub.type_vars.insert(*var, generic.clone());
        }
        if let [var] = sig.scheme.const_vars.as_slice()
            && let Some(n) = array_len
        {
            sub.const_vars.insert(*var, n);
        }
        if sig.is_effectful
            || sig.is_closure
            || sig.assoc_type.is_some()
            || array_len.is_some() != (sig.scheme.const_vars.len() == 1)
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
                "E_META",
                format!(
                    "invalid signature for reflection visitor '{name}': expected pure fn({}) -> {ret}",
                    args.iter().map(|arg|arg.ty.to_string()).collect::<Vec<_>>().join(", ")
                ),
                span,
            );
            return expr(E::UnitLit, T::Unit, span);
        }
        let callee = self.enqueue_specialization(idx, sub, depth + 1);
        self.reflection_origins.entry(callee).or_insert(span);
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

    /// Attempts to lower a `via` or `lift` dispatch hook via a local single-method interface.
    ///
    /// Returns `None` when no matching implementation exists for `shape` or the impl has no
    /// method, allowing [`Self::dispatch`] to fall back to shape-based visitor cases.
    /// When `lift` is `true`, the conversion result is wrapped in `#Ok(value)` to match the
    /// enclosing result variant type in `site.ret`.
    ///
    /// # Validation
    ///
    /// Requires exactly one pure, non-`mut` conversion method. After unifying the source
    /// and target types to instantiate any generic scheme variables, re-checks exact
    /// finalized layout equality because row unification may accept a wider record than
    /// the emitted direct call expects. Reports `E_META` and returns `Some(UnitLit)` if
    /// an impl exists but violates these constraints.
    fn interface_call(
        &mut self,
        site: &Site,
        interface: &str,
        shape: &T,
        input: &HirExpr,
        lift: bool,
    ) -> Option<HirExpr> {
        let (span, depth) = (site.span, site.depth);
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
                "E_META",
                format!("{interface} requires one pure conversion method"),
                span,
            );
            return Some(expr(E::UnitLit, T::Unit, span));
        }
        let ret = &site.ret;
        let target = if lift {
            let Some([ok]) = (match ret {
                T::Variant(arms) => arms.get("Ok").map(Vec::as_slice),
                _ => None,
            }) else {
                return Some(self.reflect_error("lift requires a result with #Ok(value)", span));
            };
            ok
        } else {
            ret
        };
        let (params, return_ty, inst) = self.tc.instantiate_fn_scheme(idx, &[], span);
        let source = self.from_hir(&input.ty);
        let dest = self.from_hir(target);
        if params.len() != 1
            || self.tc.fn_sigs[idx].is_effectful
            || self.tc.unify_types(&source, &params[0].1, span).is_err()
            || self.tc.unify_types(&dest, &return_ty, span).is_err()
        {
            self.tc.diags.error(
                "E_META",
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
                "E_META",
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
        Some(if !lift {
            call
        } else {
            expr(
                E::MakeVariant {
                    tag: "Ok".into(),
                    payloads: vec![call],
                },
                ret.clone(),
                span,
            )
        })
    }

    /// Lowers variant inspection (`VisitVariant`) and construction (`BuildVariant`) into a
    /// `match` expression with one arm per concrete tag.
    ///
    /// When `build` is `None`, matches directly on `input`, unwrapping nominal ADTs with
    /// [`HirPatternKind::NominalWrap`] and passing `(tag_str, payload)` to `visitor`.
    /// When `build` is `Some((tag_expr, unknown_visitor, fallible))`, matches on `tag_expr`,
    /// invokes `visitor(input)` to construct each arm's payload, wraps nominal outputs with
    /// [`HirExprKind::WrapNominal`], and adds a wildcard arm calling `unknown_visitor(input)`.
    ///
    /// Payload arity is normalized uniformly: zero fields become `Unit`, one field is passed
    /// directly, and multiple fields are packed into or projected from a concrete tuple.
    fn reflect_variant(
        &mut self,
        site: &Site,
        input: &HirExpr,
        output: &T,
        tags: &BTreeMap<String, Vec<T>>,
        visitor: &str,
        build: Option<(HirExpr, &str, bool)>,
    ) -> HirExpr {
        let span = site.span;
        use HirPatternKind as P;
        let ret = output.clone();
        let sum = T::Variant(tags.clone());
        let mut arms = vec![];
        let pattern = |kind, ty| HirPattern { kind, ty, span };
        for (tag, types) in tags {
            let payload = match types.as_slice() {
                [] => T::Unit,
                [t] => t.clone(),
                _ => T::Tuple(types.clone()),
            };
            let (pat, body) = if let Some((_, _, fallible)) = &build {
                let value = self.apply_visitor(
                    site,
                    visitor,
                    &payload,
                    vec![input.clone()],
                    &payload,
                    *fallible,
                );
                let mut stmts = vec![];
                let payloads = match types.len() {
                    0 => {
                        // Still evaluate the visitor for side-free validation or fallible errors.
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
                    block(stmts, value, span),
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
                let call =
                    self.visitor_call(visitor, &payload, vec![key, value], ret.clone(), None, site);
                (pat, call)
            };
            arms.push(HirMatchArm {
                pattern: pat,
                guard: None,
                body,
            });
        }
        let scrutinee = if let Some((tag, unknown, fallible)) = build {
            let body =
                self.apply_visitor(site, unknown, output, vec![input.clone()], output, fallible);
            arms.push(HirMatchArm {
                pattern: pattern(P::Wildcard, T::Str),
                guard: None,
                body,
            });
            tag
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

    /// Reports a reflection error under code `"E_META"` and returns a dummy `UnitLit`.
    fn reflect_error(&mut self, msg: impl Into<String>, span: Span) -> HirExpr {
        self.tc.diags.error("E_META", msg.into(), span);
        expr(E::UnitLit, T::Unit, span)
    }

    /// Returns the canonical reflection kind name for a concrete [`HirType`].
    ///
    /// Used both as the literal result of `R::Kind` and as the lookup key in `R::Dispatch`.
    /// Opaque nominal types always classify as `"opaque"` so their internal representation
    /// cannot be inspected through structural reflection.
    fn shape_name(&self, ty: &T) -> String {
        match ty {
            T::Nominal(n) => {
                let def = &self.type_defs[n.id.0 as usize];
                if def.is_opaque {
                    return "opaque".into();
                }
                match def.kind {
                    HirTypeDefKind::Record { .. } => "record",
                    HirTypeDefKind::Adt { .. } => "variant",
                    HirTypeDefKind::Newtype { .. } => "newtype",
                }
            }
            T::Record(_) => "record",
            T::Variant(_) => "variant",
            T::Tuple(_) => "tuple",
            T::Array(..) => "array",
            T::Vec(_) => "vec",
            T::Map(..) => "map",
            T::Weak(_) => "weak",
            T::Nullable(_) => "nullable",
            T::Bytes => "bytes",
            T::Str => "str",
            T::Unit => "unit",
            T::Bool => "bool",
            T::Char => "char",
            T::Int(k) => return k.to_string(),
            T::Float(k) => return k.to_string(),
            _ => "other",
        }
        .into()
    }

    /// Lowers `R::Dispatch` by selecting an interface conversion hook or shape visitor.
    ///
    /// Resolution order:
    /// 1. If `cases` specifies `"via"` or `"lift"`, verifies that the interface is owned
    ///    by the current module and tries [`Self::interface_call`] for nominal shapes.
    /// 2. Checks `"empty_array"` for zero-length arrays (`[T; 0]`).
    /// 3. Looks up the type's [`Self::shape_name`], binding the inner element type (and
    ///    const length for non-empty arrays) as the visitor's generic arguments.
    /// 4. Falls back to `"otherwise"`, or reports `E_META` if no case matches.
    fn dispatch(
        &mut self,
        site: &Site,
        shape: &T,
        input: HirExpr,
        cases: &BTreeMap<String, String>,
    ) -> HirExpr {
        let span = site.span;
        if let Some(interface) = cases.get("via").or_else(|| cases.get("lift")) {
            if !matches!(self.tc.interfaces.defs.get(interface), Some((Some(owner), _)) if *owner == self.tc.cur_module_id)
            {
                return self
                    .reflect_error(format!("expected a local interface '{interface}'"), span);
            }
            if matches!(shape, T::Nominal(_))
                && let Some(call) =
                    self.interface_call(site, interface, shape, &input, cases.contains_key("lift"))
            {
                return call;
            }
        }
        let mut kind = self.shape_name(shape);
        if matches!(shape, T::Array(_, 0)) && cases.contains_key("empty_array") {
            kind = "empty_array".into();
        }
        let (name, generic, n) = if let Some(name) = cases.get(&kind) {
            let (generic, n) = match shape {
                T::Vec(t) | T::Nullable(t) | T::Weak(t) => (t.as_ref(), None),
                T::Array(t, n) if kind == "array" => (t.as_ref(), Some(*n)),
                _ => (shape, None),
            };
            (name, generic, n)
        } else if let Some(name) = cases.get("otherwise") {
            (name, shape, None)
        } else {
            return self.reflect_error(format!("no reflection case for {kind} type {shape}"), span);
        };
        self.visitor_call(name, generic, vec![input], site.ret.clone(), n, site)
    }

    /// Invokes a visitor whose return type is `output` (or `site.result(output)` when
    /// `fallible`), wrapping fallible calls in [`propagate`] so errors forward via `?`.
    fn apply_visitor(
        &mut self,
        site: &Site,
        name: &str,
        generic: &T,
        args: Vec<HirExpr>,
        output: &T,
        fallible: bool,
    ) -> HirExpr {
        let ret = if fallible {
            site.result(output.clone())
        } else {
            output.clone()
        };
        let call = self.visitor_call(name, generic, args, ret, None, site);
        if fallible {
            propagate(call, output.clone(), &site.ret)
        } else {
            call
        }
    }

    /// Lowers product mapping (`R::Map`) and construction (`R::Build`) for transparent
    /// records and tuples.
    ///
    /// Building a zero-length array in tuple mode short-circuits to an empty `MakeArray`.
    /// For each field/element in canonical layout order:
    /// - **`Build`**: passes `(input, [field_name], index, [is_nullable])` to `visitor` and
    ///   assembles a `MakeTuple` or `MakeRecord` of type `target`.
    /// - **`Map`**: reads the field/element from `input`, passes `([field_name], index, value)`
    ///   to `visitor`, and collects results into a `Vec<target>` via [`Self::reflect_vec`].
    fn reflect_product(&mut self, site: &Site, op: &R, input: &HirExpr, target: &T) -> HirExpr {
        let span = site.span;
        let (build, tuple, fallible, visitor) = match op {
            R::Build {
                tuple,
                fallible,
                visitor,
            } => (true, *tuple, *fallible, visitor),
            R::Map {
                tuple,
                fallible,
                visitor,
            } => (false, *tuple, *fallible, visitor),
            _ => unreachable!(),
        };
        let product = if build { target } else { &input.ty };
        let fields = match product {
            T::Tuple(types) if tuple => types.iter().map(|t| (String::new(), t.clone())).collect(),
            T::Array(_, 0) if tuple && build => {
                return expr(E::MakeArray(vec![]), target.clone(), span);
            }
            _ if !tuple && self.shape_name(product) == "record" => {
                self.concrete_record_fields(product)
            }
            _ => {
                return self.reflect_error(
                    format!(
                        "expected a transparent {} type, found {product}",
                        if tuple { "tuple" } else { "record" }
                    ),
                    span,
                );
            }
        };
        let mut items = Vec::with_capacity(fields.len());
        let mut members = Vec::new();
        for (index, (name, t)) in fields.into_iter().enumerate() {
            let mut args = vec![];
            if build {
                args.push(input.clone());
            }
            if !tuple {
                args.push(expr(E::StrLit(name.clone()), T::Str, span));
            }
            args.push(length(index, span));
            if build {
                if !tuple {
                    // Expose optionality/nullability so builders can distinguish missing vs. present keys.
                    args.push(expr(E::BoolLit(matches!(t, T::Nullable(_))), T::Bool, span));
                }
                let value = self.apply_visitor(site, visitor, &t, args, &t, fallible);
                if tuple {
                    items.push(value);
                } else {
                    members.push((name, value));
                }
            } else {
                let receiver = Box::new(input.clone());
                let read = if tuple {
                    E::TupleIndex { receiver, index }
                } else {
                    E::FieldAccess {
                        receiver,
                        field: name,
                        field_index: index,
                    }
                };
                args.push(expr(read, t.clone(), span));
                items.push(self.apply_visitor(site, visitor, &t, args, target, fallible));
            }
        }
        if !build {
            return self.reflect_vec(target.clone(), items, span);
        }
        let kind = if tuple {
            E::MakeTuple(items)
        } else {
            E::MakeRecord { fields: members }
        };
        expr(kind, target.clone(), span)
    }

    /// Expands a [`TypedExprKind::Reflect`] operation into ordinary concrete HIR.
    ///
    /// Pure type queries (`Kind`, `Arity`, `FieldCount`, `FieldNames`, `TagNames`) return
    /// immediately without requiring an input operand. All value-level reflection operations
    /// first snapshot `input` into an immutable synthetic local (`reflected_<id>`) so that
    /// even zero-field products evaluate their operand exactly once and early returns from
    /// fallible visitors have standard RC edges.
    ///
    /// # Arguments
    ///
    /// - `op`: The reflection operation kind and any statically captured visitor names or
    ///   sub-expressions (e.g. `Fold::seed` or `BuildVariant::tag`).
    /// - `target`: Finalized concrete target type (the inspected type for queries/dispatch,
    ///   the accumulator type for `Fold`, the field/element output type for `Field`/`Map`,
    ///   or the constructed type for `Build*`).
    /// - `input`: Specialized operand expression for value-level reflection operations.
    /// - `output`: Finalized result type of the reflection expression itself.
    /// - `subst`: Active monomorphization substitution for specializing nested expressions.
    /// - `depth`: Current specialization recursion depth.
    /// - `span`: Origin source span preserved across nested reflection expansions.
    ///
    /// # Panics
    ///
    /// Panics if `input` is `None` for any value-level reflection operation.
    pub(super) fn expand_reflection(
        &mut self,
        op: &R,
        target: T,
        input: Option<HirExpr>,
        output: T,
        subst: &MonoSubst,
        depth: usize,
        span: Span,
    ) -> HirExpr {
        if matches!(op, R::Kind) {
            return expr(E::StrLit(self.shape_name(&target)), T::Str, span);
        }
        if matches!(op, R::FieldNames | R::TagNames | R::FieldCount | R::Arity) {
            let names: Vec<String> = match op {
                R::FieldNames | R::FieldCount if self.shape_name(&target) == "record" => self
                    .concrete_record_fields(&target)
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect(),
                R::TagNames if let Some(tags) = self.variant_arms(&target) => {
                    tags.keys().cloned().collect()
                }
                R::Arity => {
                    let n = match &target {
                        T::Tuple(ts) => ts.len(),
                        T::Array(_, n) => *n,
                        _ if self.shape_name(&target) == "record" => {
                            self.concrete_record_fields(&target).len()
                        }
                        _ if let Some(tags) = self.variant_arms(&target) => tags.len(),
                        _ => {
                            return self
                                .reflect_error(format!("cannot query arity of {target}"), span);
                        }
                    };
                    return length(n, span);
                }
                _ => {
                    return self
                        .reflect_error(format!("invalid field or tag query on {target}"), span);
                }
            };
            if matches!(op, R::FieldCount) {
                return length(names.len(), span);
            }
            let items = names
                .into_iter()
                .map(|name| expr(E::StrLit(name), T::Str, span))
                .collect();
            return self.reflect_vec(T::Str, items, span);
        }
        let ret = self.tc.fn_sigs[self.active_idx].ret_ty.clone();
        // Dispatch visitors return the reflection expression's own output type rather
        // than forwarding errors through the enclosing function's return type.
        let site = Site {
            ret: if matches!(op, R::Dispatch(_)) {
                output.clone()
            } else {
                self.finalize_ty(&ret, subst, span)
            },
            depth,
            span,
        };
        let input = input.expect("value reflection requires an operand");
        // Even a zero-field product evaluates its operand exactly once. Bind a
        // snapshot before user visitors so early returns have ordinary RC edges.
        let id = self.alloc_synth_local();
        let name = format!("reflected_{}", id.0);
        let ty = input.ty.clone();
        let bind = HirStmt::Let {
            id,
            name: name.clone(),
            is_mut: false,
            ty: ty.clone(),
            value: input,
            span,
        };
        let input = expr(E::Local(id, name), ty, span);
        let value = match op {
            R::Fold {
                seed,
                visitor,
                fallible,
            } => {
                if self.shape_name(&input.ty) != "record" {
                    return self.reflect_error("fold_fields requires a transparent record", span);
                }
                let mut accumulator = self.specialize_expr(seed, Some(&target), subst, depth);
                let mut steps = Vec::new();
                // Use a flat chain of locals. The accumulator is consumed once
                // per step, avoiding a temporary vector or a deep expression tree.
                for (index, (field, t)) in self
                    .concrete_record_fields(&input.ty)
                    .into_iter()
                    .enumerate()
                {
                    let id = self.alloc_synth_local();
                    let name = format!("acc_{}", id.0);
                    steps.push(HirStmt::Let {
                        id,
                        name: name.clone(),
                        is_mut: false,
                        ty: target.clone(),
                        value: accumulator,
                        span,
                    });
                    let read = expr(
                        E::FieldAccess {
                            receiver: Box::new(input.clone()),
                            field: field.clone(),
                            field_index: index,
                        },
                        t.clone(),
                        span,
                    );
                    let args = vec![
                        expr(E::Local(id, name), target.clone(), span),
                        expr(E::StrLit(field), T::Str, span),
                        length(index, span),
                        read,
                    ];
                    accumulator = self.apply_visitor(&site, visitor, &t, args, &target, *fallible);
                }
                block(steps, accumulator, span)
            }
            R::Field(key) => {
                if self.shape_name(&input.ty) != "record" {
                    return self.reflect_error("field requires a transparent record", span);
                }
                let fields = self.concrete_record_fields(&input.ty);
                let Some(index) = fields.iter().position(|(name, _)| name == key) else {
                    return self.reflect_error(format!("missing field '{key}'"), span);
                };
                if fields[index].1 != target {
                    return self.reflect_error(
                        format!(
                            "field '{key}' has type {}, expected {target}",
                            fields[index].1
                        ),
                        span,
                    );
                }
                expr(
                    E::FieldAccess {
                        receiver: Box::new(input),
                        field: key.clone(),
                        field_index: index,
                    },
                    target,
                    span,
                )
            }
            R::Dispatch(cases) => self.dispatch(&site, &target, input, cases),
            R::Map { .. } | R::Build { .. } => self.reflect_product(&site, op, &input, &target),
            R::VisitVariant(_) | R::BuildVariant { .. } => {
                let (shape, visitor, build) = match op {
                    R::VisitVariant(f) => (&input.ty, f, None),
                    R::BuildVariant {
                        fallible,
                        tag,
                        visitor,
                        unknown,
                    } => {
                        let key = self.specialize_expr(tag, Some(&T::Str), subst, depth);
                        (&target, visitor, Some((key, unknown.as_str(), *fallible)))
                    }
                    _ => unreachable!(),
                };
                let Some(arms) = self.variant_arms(shape) else {
                    return self.reflect_error("expected a transparent variant", span);
                };
                self.reflect_variant(&site, &input, &output, &arms.clone(), visitor, build)
            }
            R::VisitInner(visitor) | R::BuildInner(visitor, _) => {
                let build = matches!(op, R::BuildInner(..));
                let shape = if build { &target } else { &input.ty };
                let T::Nominal(n) = shape else {
                    return self.reflect_error("expected a newtype", span);
                };
                let def = &self.type_defs[n.id.0 as usize];
                let HirTypeDefKind::Newtype { inner } = &def.kind else {
                    return self.reflect_error("expected a newtype", span);
                };
                if def.is_opaque {
                    return self.reflect_error("cannot reflect an opaque type", span);
                }
                let inner = inner.clone();
                if build {
                    let value = self.apply_visitor(
                        &site,
                        visitor,
                        &inner,
                        vec![input],
                        &inner,
                        matches!(op, R::BuildInner(_, true)),
                    );
                    expr(E::WrapNominal(Box::new(value)), target, span)
                } else {
                    let read = expr(E::UnwrapNominal(Box::new(input)), inner.clone(), span);
                    self.apply_visitor(&site, visitor, &inner, vec![read], &target, false)
                }
            }
            R::Kind | R::Arity | R::FieldCount | R::FieldNames | R::TagNames => unreachable!(),
        };
        block(vec![bind], value, span)
    }
}
