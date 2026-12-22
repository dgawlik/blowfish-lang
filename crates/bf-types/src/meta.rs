//! Compiler-owned metadata descriptors and type-checking for `std::meta`.
//!
//! Metadata is emitted lazily: only explicit `std::meta` queries and vtable
//! entries for `dyn` objects request a [`Descriptor`]. Each distinct descriptor
//! is interned in `TypeChecker::metadata` and lowered to a `$meta<id>` entry in
//! read-only data (`rodata_consts`).
//!
//! This module handles the front-end half of `std::meta`:
//! - **Metadata queries** (`info`, `name`, `type_name`, `doc`, `module_info`,
//!   `field_info`) resolve static declarations (interfaces, aliases, functions,
//!   interface methods, modules, and fields) eagerly to constant references,
//!   while deferring arbitrary types and runtime values to
//!   `TypedExprKind::Meta` so monomorphization can either intern the concrete
//!   descriptor or dispatch through vtable slot 0 for `dyn` values.
//! - **Structural reflection** (`kind`, `arity`, `field`, `dispatch`,
//!   `map_fields`, `fold_fields`, `build_variant`, etc.) validates operand
//!   arities, closure restrictions, and static callback/dispatch operands,
//!   emitting `TypedExprKind::Reflect` for expansion during monomorphization
//!   once all generic and row variables are concrete.
use super::*;
use interfaces::{named, spelling};

/// Returns `(value_operands, static_operands)` for a `std::meta` reflection
/// intrinsic, or `None` if `name` is not a reflection operation.
///
/// Only value operands participate in the inference call graph; the remaining
/// operands are static identifiers, string literals, or a dispatch table
/// consumed during specialization. Excluding static callback names prevents
/// artificial recursion edges and allows generic generalization.
///
/// Fallible `try_`-prefixed variants share the same arity as their infallible
/// counterparts.
pub(super) fn reflection_arity(name: &str) -> Option<(usize, usize)> {
    match name {
        "kind" | "arity" | "tag_names" | "field_names" | "field_count" => Some((0, 0)),
        "field" | "dispatch" | "visit_variant" | "visit_inner" => Some((1, 1)),
        _ => match name.strip_prefix("try_").unwrap_or(name) {
            "build_inner" | "map_fields" | "map_tuple" | "build_fields" | "build_tuple" => {
                Some((1, 1))
            }
            "fold_fields" => Some((2, 1)),
            "build_variant" => Some((2, 2)),
            _ => None,
        },
    }
}

/// Compiler-owned metadata payload describing a type, function, alias, field,
/// interface, or module.
///
/// Derives `Eq` and `Hash` so identical descriptors are deduplicated in
/// `TypeChecker::metadata` and share a single read-only constant slot.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Descriptor {
    /// Short declaration name (or mapped built-in name such as `"Int"`).
    pub name: String,
    /// Defining module path (or `"std"` for built-in/prelude items).
    pub module: String,
    /// Canonical type or signature spelling.
    pub type_name: String,
    /// Variant tag identifying the item category (`"Type"`, `"Fn"`, `"Alias"`,
    /// `"OpaqueType"`, `"Field"`, `"Interface"`, or `"Module"`).
    pub kind: &'static str,
    /// Joined doc-comment lines, or `None` when no documentation is attached.
    pub doc: Option<String>,
}
impl Descriptor {
    /// Constructs a [`Descriptor`], joining non-empty doc lines with `'\n'` and
    /// normalizing an empty slice to `None`.
    fn new(name: &str, module: &str, type_name: &str, kind: &'static str, docs: &[String]) -> Self {
        Self {
            name: name.into(),
            module: module.into(),
            type_name: type_name.into(),
            kind,
            doc: (!docs.is_empty()).then(|| docs.join("\n")),
        }
    }
    /// Encodes this descriptor as a constant HIR record value matching
    /// [`meta_ty`].
    ///
    /// Fields are emitted in alphabetical order (`doc`, `kind`, `module`,
    /// `name`, `type_name`) to match the canonical `BTreeMap` layout of
    /// `Ty::Record`.
    pub fn value(&self) -> HirConstVal {
        use HirConstVal as C;
        C::Record(vec![
            (
                "doc".into(),
                self.doc
                    .as_ref()
                    .map(|s| C::Some(Box::new(C::Str(s.clone()))))
                    .unwrap_or(C::Null),
            ),
            (
                "kind".into(),
                C::Variant {
                    tag: self.kind.into(),
                    payloads: vec![],
                },
            ),
            ("module".into(), C::Str(self.module.clone())),
            ("name".into(), C::Str(self.name.clone())),
            ("type_name".into(), C::Str(self.type_name.clone())),
        ])
    }
}

/// Constructs the canonical structural record type for a `std::meta`
/// descriptor:
/// `{ doc: Str?, kind: #Type | #Fn | #Alias | #OpaqueType | #Field | #Interface | #Module, module: Str, name: Str, type_name: Str }`.
pub(super) fn meta_ty() -> Ty {
    let kind = Ty::Variant {
        arms: [
            "Type",
            "Fn",
            "Alias",
            "OpaqueType",
            "Field",
            "Interface",
            "Module",
        ]
        .into_iter()
        .map(|n| (n.into(), vec![]))
        .collect(),
        open_var: None,
    };
    Ty::Record {
        tail: None,
        fields: [
            ("name", Ty::str()),
            ("type_name", Ty::str()),
            ("module", Ty::str()),
            ("doc", Ty::nullable(Ty::str())),
            ("kind", kind),
        ]
        .into_iter()
        .map(|(k, ty)| {
            (
                k.into(),
                RecordFieldTy {
                    ty,
                    optional: false,
                },
            )
        })
        .collect(),
    }
}

impl TypeChecker<'_> {
    /// Builds a [`Descriptor`] for a resolved type and its canonical spelling.
    ///
    /// For nominal types, looks up the owning module and source AST doc
    /// comments, marking opaque definitions as `"OpaqueType"`. For non-nominal
    /// types, maps canonical numeric spellings `"i64"` and `"f64"` to `"Int"`
    /// and `"Float"` under module `"std"` with no docs.
    pub(super) fn describe(&self, t: &Ty, canonical: &str) -> Descriptor {
        if let Ty::Nominal { def_id, .. } = t {
            let def = &self.nominal_defs[def_id.0 as usize];
            let module = &self.module_names[def.module_id.0 as usize];
            let docs = self.sources[def.module_id.0 as usize]
                .items
                .iter()
                .find_map(|i| match i {
                    ast::Item::Type(td) if td.name.node == def.name => Some(td.docs.as_slice()),
                    _ => None,
                })
                .unwrap_or_default();
            Descriptor::new(
                &def.name,
                module,
                canonical,
                if def.is_opaque { "OpaqueType" } else { "Type" },
                docs,
            )
        } else {
            let name = match canonical {
                "i64" => "Int",
                "f64" => "Float",
                s => s,
            };
            Descriptor::new(name, "std", name, "Type", &[])
        }
    }
    /// Interns `desc` in `self.metadata` and returns a `ConstRef` expression
    /// referencing its deduplicated `$meta<id>` constant in `rodata_consts`.
    fn descriptor_expr(&mut self, desc: Descriptor, span: Span) -> TypedExpr {
        let ty = meta_ty();
        let const_id = *self.metadata.entry(desc.clone()).or_insert_with(|| {
            let id = self.rodata_consts.len();
            self.rodata_consts
                .push((format!("$meta{id}"), ty.clone(), desc.value()));
            id
        });
        TypedExpr {
            kind: TypedExprKind::ConstRef { const_id },
            ty,
            span,
        }
    }
    /// Builds a `"Fn"` [`Descriptor`] from a function or interface-method AST
    /// declaration in module index `m`.
    ///
    /// Unannotated parameters fall back to their parameter name, and omitted
    /// return types default to `"Unit"`. Effectful declarations receive an
    /// `"effect "` prefix in `type_name`.
    fn function_descriptor(&self, f: &ast::FnDecl, m: usize) -> Descriptor {
        let params = f
            .params
            .iter()
            .map(|p| {
                p.ty.as_ref()
                    .map(spelling)
                    .unwrap_or_else(|| p.name.node.clone())
            })
            .collect::<Vec<_>>()
            .join(", ");
        let ret = f
            .ret_type
            .as_ref()
            .map(spelling)
            .unwrap_or_else(|| "Unit".into());
        let ty = format!(
            "{}fn({params}) -> {ret}",
            if f.effect.is_some() { "effect " } else { "" }
        );
        Descriptor::new(&f.name.node, &self.module_names[m], &ty, "Fn", &f.docs)
    }
    /// Type-checks a `std::meta` query or compile-time reflection call.
    ///
    /// Handles three forms:
    /// 1. **Reflection intrinsics** (recognized by [`reflection_arity`]):
    ///    validates operand counts, closure restrictions, fallible return-type
    ///    shape, and static callback/dispatch operands, producing a
    ///    `TypedExprKind::Reflect` node for monomorphization.
    /// 2. **Module and field queries** (`module_info`, `field_info`): interns
    ///    the current module's descriptor or delegates to [`Self::field_info`].
    /// 3. **Descriptor queries** (`name`, `type_name`, `doc`, `info`): resolves
    ///    interfaces, type aliases, unshadowed function declarations, and
    ///    interface methods eagerly into constant references; defers arbitrary
    ///    types and value expressions via `TypedExprKind::Meta`.
    ///
    /// # Arguments
    /// - `op`: Unqualified member name invoked on `meta` (e.g. `"info"`,
    ///   `"dispatch"`, `"try_map_fields"`).
    /// - `targs`: Explicit type arguments supplied at the call site.
    /// - `args`: Value and static operands supplied at the call site.
    /// - `span`: Source span of the full call expression for diagnostics.
    ///
    /// # Returns
    /// The typed expression for the query or reflection call. On invalid
    /// invocations, emits `E_META` and returns a `UnitLit` recovery node.
    pub(super) fn meta_call(
        &mut self,
        op: &str,
        targs: &[ast::TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        let m = self.cur_module_id.0 as usize;
        let mut fail = |msg: &str| {
            self.diags.error("E_META", msg, span);
            TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: Ty::unit(),
                span,
            }
        };
        // Callback names are compile-time operands, not first-class closures.
        // In particular, each field can instantiate the same visitor differently.
        use Reflection as R;
        let plain = op.strip_prefix("try_").unwrap_or(op);
        let fallible = plain != op;
        if let Some((values, names)) = reflection_arity(op) {
            let explicit_result = op == "dispatch" && targs.len() == 2;
            if args.len() != values + names || !(targs.len() == 1 || explicit_result) {
                return fail(&format!(
                    "meta.{op} expects one type argument and {} operands",
                    values + names
                ));
            }
            // Without an explicit result type, dispatch inherits the enclosing
            // named function's return type; try_ operations early-return into it.
            if (fallible || (op == "dispatch" && !explicit_result))
                && !self.closure_frames.is_empty()
            {
                return fail(
                    "use dispatch[T, R] inside closures, and call fallible visitors in a named function",
                );
            }
            if fallible {
                // Fallible reflection propagates errors through a closed result
                // variant carrying a single-payload `#Ok` arm plus at least one error arm.
                let ret = self.subst.resolve(&self.cur_ret_ty);
                let valid = match ret {
                    Ty::Variant {
                        arms,
                        open_var: None,
                    } => arms.len() > 1 && matches!(arms.get("Ok").map(Vec::as_slice), Some([_])),
                    _ => false,
                };
                if !valid {
                    return fail(
                        "try_ reflection needs a closed function result with #Ok(value) and an error arm",
                    );
                }
            }
            let ident = |i: usize| match &args[i].expr.kind {
                ast::ExprKind::Ident(name) => Some(name.clone()),
                _ => None,
            };
            let operation = match plain {
                "kind" => R::Kind,
                "arity" => R::Arity,
                "field_names" => R::FieldNames,
                "field_count" => R::FieldCount,
                "tag_names" => R::TagNames,
                "field" => {
                    let ast::ExprKind::StrLit(key) = &args[1].expr.kind else {
                        return fail("field requires a literal field name");
                    };
                    R::Field(key.clone())
                }
                "dispatch" => {
                    let ast::ExprKind::RecordLit { base: None, fields } = &args[1].expr.kind else {
                        return fail(
                            "dispatch expects a literal table of shape names and functions",
                        );
                    };
                    let mut cases = BTreeMap::new();
                    for field in fields {
                        let key = &field.name.node;
                        let name = match &field.value.kind {
                            ast::ExprKind::Ident(n) => n,
                            ast::ExprKind::TypeRef { path, type_args }
                                if path.len() == 1 && type_args.is_empty() =>
                            {
                                &path[0]
                            }
                            _ => {
                                return fail(
                                    "each dispatch case requires a local function or interface name",
                                );
                            }
                        };
                        if !matches!(
                            key.as_str(),
                            "via"
                                | "lift"
                                | "otherwise"
                                | "record"
                                | "variant"
                                | "newtype"
                                | "vec"
                                | "array"
                                | "empty_array"
                                | "nullable"
                                | "tuple"
                                | "bool"
                                | "char"
                                | "str"
                                | "bytes"
                                | "unit"
                                | "f32"
                                | "f64"
                                | "i8"
                                | "i16"
                                | "i32"
                                | "i64"
                                | "i128"
                                | "isize"
                                | "u8"
                                | "u16"
                                | "u32"
                                | "u64"
                                | "u128"
                                | "usize"
                                | "map"
                                | "weak"
                                | "opaque"
                                | "other"
                        ) {
                            return fail(&format!("unknown reflection case '{key}'"));
                        }
                        if cases.insert(key.clone(), name.clone()).is_some() {
                            return fail(&format!("duplicate reflection case '{key}'"));
                        }
                    }
                    // `via` (direct trait dispatch) and `lift` (lifted wrapper)
                    // are competing interface-dispatch strategies.
                    if cases.contains_key("via") && cases.contains_key("lift") {
                        return fail("choose either via or lift for interface dispatch");
                    }
                    R::Dispatch(cases)
                }
                "fold_fields" => {
                    let Some(visitor) = ident(2) else {
                        return fail("expected a local fold function name");
                    };
                    let acc = self.resolve_type_arg_as_type(&targs[0]);
                    let seed = self.check_expr(&args[1].expr, Some(&acc));
                    self.coerce_or_error(&seed.ty, &acc, args[1].span);
                    R::Fold {
                        seed: Box::new(seed),
                        visitor,
                        fallible,
                    }
                }
                "build_variant" => {
                    let (Some(visitor), Some(unknown)) = (ident(2), ident(3)) else {
                        return fail("expected payload and unknown-tag functions");
                    };
                    let tag = self.check_expr(&args[1].expr, Some(&Ty::str()));
                    self.coerce_or_error(&tag.ty, &Ty::str(), args[1].span);
                    R::BuildVariant {
                        fallible,
                        tag: Box::new(tag),
                        visitor,
                        unknown,
                    }
                }
                _ => {
                    let Some(visitor) = ident(1) else {
                        return fail("expected a local visitor function name");
                    };
                    match plain {
                        "map_fields" | "map_tuple" => R::Map {
                            tuple: plain == "map_tuple",
                            fallible,
                            visitor,
                        },
                        "build_fields" | "build_tuple" => R::Build {
                            tuple: plain == "build_tuple",
                            fallible,
                            visitor,
                        },
                        "visit_variant" => R::VisitVariant(visitor),
                        "visit_inner" => R::VisitInner(visitor),
                        "build_inner" => R::BuildInner(visitor, fallible),
                        _ => unreachable!(),
                    }
                }
            };
            // Mark modules using callback-driven reflection so monomorphization
            // tracks specialization depth/origins for them; `field` takes only a string literal.
            if names > 0 && op != "field" {
                self.reflection_modules.insert(self.cur_module_id);
            }
            self.reject_mut_args(args);
            let target = self.resolve_type_arg_as_type(&targs[0]);
            let input = args
                .first()
                .map(|arg| Box::new(self.check_expr(&arg.expr, None)));
            let ty = match &operation {
                R::Dispatch(_) if explicit_result => self.resolve_type_arg_as_type(&targs[1]),
                R::Dispatch(_) => self.cur_ret_ty.clone(),
                R::Map { .. } => Ty::Vec(Box::new(target.clone())),
                R::Kind => Ty::str(),
                R::Arity | R::FieldCount => Ty::int(IntKind::Usize),
                R::FieldNames | R::TagNames => Ty::Vec(Box::new(Ty::str())),
                _ => target.clone(),
            };
            return TypedExpr {
                kind: TypedExprKind::Reflect {
                    op: operation,
                    target,
                    input,
                },
                ty,
                span,
            };
        }
        if op == "module_info" && args.is_empty() && targs.is_empty() {
            let n = &self.module_names[m];
            return self.descriptor_expr(
                Descriptor::new(
                    n.rsplit("::").next().unwrap_or(n),
                    n,
                    n,
                    "Module",
                    &self.sources[m].module_docs,
                ),
                span,
            );
        }
        if op == "field_info" && args.len() == 1 && targs.len() == 1 {
            let ty = self.resolve_type_arg_as_type(&targs[0]);
            return self.field_info(&ty, &args[0].expr, span);
        }
        if !matches!(op, "name" | "type_name" | "doc" | "info") || args.len() + targs.len() != 1 {
            return fail("invalid metadata query");
        }
        let mut info = None;
        if let Some(t) = targs.first() {
            // Interfaces and aliases have no distinct runtime representation
            // after lowering, so resolve their descriptors eagerly here.
            if let Some(te) = t.as_type()
                && let ast::TypeExprKind::Named { path, .. } = &te.kind
            {
                let (name, _) = named(te);
                if let Some((owner, i)) = self.interfaces.defs.get(name) {
                    let module = owner
                        .map(|id| self.module_names[id.0 as usize].as_str())
                        .unwrap_or("std");
                    info = Some(self.descriptor_expr(
                        Descriptor::new(name, module, name, "Interface", &i.docs),
                        span,
                    ));
                } else if let Some((id, n)) = self.lookup_alias_path(path, span) {
                    let decl = &self.aliases_by_mod_name[&(id, n.clone())].decl;
                    info = Some(self.descriptor_expr(
                        Descriptor::new(
                            &n,
                            &self.module_names[id.0 as usize],
                            &spelling(te),
                            "Alias",
                            &decl.docs,
                        ),
                        span,
                    ));
                }
            }
            if info.is_none() {
                let ty = self.resolve_type_arg_as_type(t);
                info = Some(TypedExpr {
                    kind: TypedExprKind::Meta {
                        target: ty,
                        value: None,
                    },
                    ty: meta_ty(),
                    span,
                });
            }
        } else {
            let a = &args[0].expr;
            // Check unshadowed function declarations and interface methods before
            // type-checking `a` as a general value expression.
            if let ast::ExprKind::Ident(name) = &a.kind
                && self.lookup_any_lexical_readonly(name).is_none()
            {
                let ids = self.lookup_fn_candidates(name);
                if ids.len() > 1 {
                    self.diags.error(
                        "E_AMBIGUOUS_CALL",
                        "overloaded function requires disambiguation",
                        span,
                    );
                }
                if let Some(id) = ids.first() {
                    let sig = &self.fn_sigs[id.0 as usize];
                    let mid = sig.module_id.0 as usize;
                    if let Some(f) = self.sources[mid].items.iter().find_map(|i| match i {
                        ast::Item::Fn(f) if f.span == sig.span => Some(f),
                        _ => None,
                    }) {
                        info = Some(self.descriptor_expr(self.function_descriptor(f, mid), span));
                    }
                }
            }
            if let ast::ExprKind::FieldAccess { receiver, field } = &a.kind
                && let ast::ExprKind::TypeRef { path, .. } = &receiver.kind
                && let Some((owner, i)) = path.last().and_then(|k| self.interfaces.defs.get(k))
                && let Some(f) = i.methods.iter().find(|f| f.name.node == field.node)
            {
                info = Some(self.descriptor_expr(
                    self.function_descriptor(f, owner.map_or(m, |v| v.0 as usize)),
                    span,
                ));
            }
            if info.is_none() {
                let value = self.check_expr(a, None);
                info = Some(TypedExpr {
                    kind: TypedExprKind::Meta {
                        target: value.ty.clone(),
                        value: Some(Box::new(value)),
                    },
                    ty: meta_ty(),
                    span,
                });
            }
        }
        let info = info.unwrap();
        if op == "info" {
            info
        } else {
            TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    receiver: Box::new(info),
                    field: op.into(),
                },
                ty: if op == "doc" {
                    Ty::nullable(Ty::str())
                } else {
                    Ty::str()
                },
                span,
            }
        }
    }
    /// Lowers `meta.field_info[T](key)` to a nullable descriptor lookup.
    ///
    /// Inspects nominal record declarations only when the type is non-opaque or
    /// defined in the current module, preventing private layout leakage across
    /// modules. Structural `Ty::Record` types expose their field names and
    /// formatted types with no docs.
    ///
    /// Emits a `let $field = <key>` binding followed by a right-nested `if`
    /// chain returning the matching interned `"Field"` descriptor or `null`.
    /// When `key` is a string literal, non-matching fields are pruned eagerly.
    fn field_info(&mut self, ty: &Ty, key: &ast::Expr, span: Span) -> TypedExpr {
        let value = self.check_expr(key, Some(&Ty::str()));
        self.coerce_or_error(&value.ty, &Ty::str(), key.span);
        let id = LocalId(self.next_local_id);
        self.next_local_id += 1;
        let name = "$field".to_string();
        let mut fields = vec![];
        if let Ty::Nominal { def_id, .. } = ty {
            let def = &self.nominal_defs[def_id.0 as usize];
            let m = def.module_id.0 as usize;
            if !def.is_opaque || def.module_id == self.cur_module_id {
                for item in &self.sources[m].items {
                    if let ast::Item::Type(t) = item
                        && t.name.node == def.name
                        && let ast::TypeExprKind::Record { fields: fs, .. } = &t.body.kind
                    {
                        for f in fs {
                            fields.push(Descriptor::new(
                                &f.name.node,
                                &self.module_names[m],
                                &spelling(&f.ty),
                                "Field",
                                &f.docs,
                            ));
                        }
                    }
                }
            }
        } else if let Ty::Record { fields: fs, .. } = ty {
            for (n, f) in fs {
                fields.push(Descriptor::new(
                    n,
                    &self.module_names[self.cur_module_id.0 as usize],
                    &self.subst.format_ty_with_defs(&f.ty, &self.nominal_defs),
                    "Field",
                    &[],
                ));
            }
        }
        let ty = Ty::nullable(meta_ty());
        let mut tail = TypedExpr {
            kind: TypedExprKind::NullLit,
            ty: ty.clone(),
            span,
        };
        for f in fields {
            // Skip non-matching fields when the lookup key is statically known.
            if let ast::ExprKind::StrLit(s) = &key.kind
                && *s != f.name
            {
                continue;
            }
            let lhs = TypedExpr {
                kind: TypedExprKind::Local(id, name.clone()),
                ty: Ty::str(),
                span,
            };
            let rhs = TypedExpr {
                kind: TypedExprKind::StrLit(f.name.clone()),
                ty: Ty::str(),
                span,
            };
            let cond = TypedExpr {
                kind: TypedExprKind::Binary {
                    op: HirBinaryOp::Eq,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                    operand_ty: Ty::str(),
                },
                ty: Ty::bool(),
                span,
            };
            let then_block = TypedBlock {
                stmts: vec![],
                tail: Some(Box::new(self.descriptor_expr(f, span))),
                ty: meta_ty(),
                span,
            };
            tail = TypedExpr {
                kind: TypedExprKind::If {
                    cond: Box::new(cond),
                    then_block,
                    else_branch: Some(Box::new(tail)),
                },
                ty: ty.clone(),
                span,
            };
        }
        let stmt = TypedStmt::Let {
            id,
            name,
            is_mut: false,
            ty: Ty::str(),
            value,
            span,
        };
        TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts: vec![stmt],
                tail: Some(Box::new(tail)),
                ty: ty.clone(),
                span,
            }),
            ty,
            span,
        }
    }
}
