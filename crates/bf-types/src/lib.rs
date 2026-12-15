//! Stage 2: Hindley-Milner Type & Effect Inference for Blowfish Sprint 1.
//!
//! Responsibilities:
//! - HM type inference for core scalars (`Int`/`i64`, `Float`/`f64`, `i8..i128`, `u8..u128`,
//!   `isize`, `usize`, `f32`, `f64`, `Bool`, `Char`, `Str`, `Unit`, `Never`, and `[#Ok(T) | #Overflow]`).
//! - Site-local lossless numeric widening and integer-first deterministic join (`LANGUAGE.md §3.1`).
//! - Checked (`try_to_*`) and truncating (`trunc_to_*`) downcasts.
//! - Pure `fn` vs `effect fn` / `effect<...>` enforcement and inter-procedural effect inference.
//! - Shadowing guardrail (`W_SHADOW_OUTER_MUT`) and `main` signature validation.

pub mod aliasing;
mod builtins;
pub mod widening;

use bf_diagnostics::{DiagnosticBag, Span};
use bf_hir::*;
use bf_syntax::ast::{self, BinaryOp, UnaryOp};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use widening::{can_widen, numeric_join};

/// Internal HM type representation with unification variables.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ty {
    Concrete(HirType),
    /// Unconstrained HM type variable.
    Var(u32),
    /// Integer literal variable (unifies with any `IntKind`; defaults to `i64`).
    IntLit(u32),
    /// Float literal variable (unifies with `f32`/`f64`; defaults to `f64`).
    FloatLit(u32),
    /// `Vec[T]` with inferable element type.
    Vec(Box<Ty>),
    /// `Map[K, V]` with inferable key & value types.
    Map(Box<Ty>, Box<Ty>),
    /// `RawVal[T]` with inferable payload type.
    RawVal(Box<Ty>),
    /// Flat nullable `T?` (`T?? == T?`, `LANGUAGE.md §3.2`).
    Nullable(Box<Ty>),
    /// First-class range value (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`).
    Range(RangeKind, Option<Box<Ty>>),
    /// `[#Ok(inner) | #Overflow]` checked-downcast result (preserved for Sprint 1 goldens).
    CheckedOverflow(Box<Ty>),
    /// Structural `#Tag` variant (`open_var: Some(id)` accumulates tags from `?` and `#Tag` sites).
    Variant {
        arms: BTreeMap<String, Option<Ty>>,
        open_var: Option<u32>,
    },
}

impl Ty {
    fn int(k: IntKind) -> Self {
        Ty::Concrete(HirType::Int(k))
    }
    fn float(k: FloatKind) -> Self {
        Ty::Concrete(HirType::Float(k))
    }
    fn bool() -> Self {
        Ty::Concrete(HirType::Bool)
    }
    fn char() -> Self {
        Ty::Concrete(HirType::Char)
    }
    fn str() -> Self {
        Ty::Concrete(HirType::Str)
    }
    fn bytes() -> Self {
        Ty::Concrete(HirType::Bytes)
    }
    fn rc_stats() -> Self {
        Ty::Concrete(HirType::RcStats)
    }
    fn unit() -> Self {
        Ty::Concrete(HirType::Unit)
    }
    fn never() -> Self {
        Ty::Concrete(HirType::Never)
    }
    fn nullable(inner: Ty) -> Self {
        match inner {
            Ty::Nullable(_) => inner,
            Ty::Concrete(HirType::Nullable(_)) => inner,
            other => Ty::Nullable(Box::new(other)),
        }
    }
    fn ok_err(ok_ty: Ty, err_tag: &str, err_ty: Option<Ty>) -> Self {
        let mut arms = BTreeMap::new();
        arms.insert("Ok".to_string(), Some(ok_ty));
        arms.insert(err_tag.to_string(), err_ty);
        Ty::Variant {
            arms,
            open_var: None,
        }
    }
    fn testing_result() -> Self {
        Ty::ok_err(Ty::unit(), "Fail", Some(Ty::str()))
    }
}

/// Union-find / substitution table for HM inference variables.
#[derive(Default)]
struct TypeSubst {
    next_var: u32,
    bindings: HashMap<u32, Ty>,
    /// Accumulated arms for open variant row variables (`open_var` ID -> arms).
    open_variant_arms: HashMap<u32, BTreeMap<String, Option<Ty>>>,
}

impl TypeSubst {
    fn fresh_var(&mut self) -> Ty {
        let id = self.next_var;
        self.next_var += 1;
        Ty::Var(id)
    }

    fn fresh_int_lit(&mut self) -> Ty {
        let id = self.next_var;
        self.next_var += 1;
        Ty::IntLit(id)
    }

    fn fresh_float_lit(&mut self) -> Ty {
        let id = self.next_var;
        self.next_var += 1;
        Ty::FloatLit(id)
    }

    fn fresh_open_variant(&mut self, initial_arms: BTreeMap<String, Option<Ty>>) -> Ty {
        let id = self.next_var;
        self.next_var += 1;
        self.open_variant_arms.insert(id, initial_arms.clone());
        Ty::Variant {
            arms: initial_arms,
            open_var: Some(id),
        }
    }

    fn resolve(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Var(id) | Ty::IntLit(id) | Ty::FloatLit(id) => {
                if let Some(bound) = self.bindings.get(id) {
                    self.resolve(bound)
                } else {
                    ty.clone()
                }
            }
            Ty::Vec(inner) => Ty::Vec(Box::new(self.resolve(inner))),
            Ty::Map(k, v) => Ty::Map(Box::new(self.resolve(k)), Box::new(self.resolve(v))),
            Ty::RawVal(inner) => Ty::RawVal(Box::new(self.resolve(inner))),
            Ty::Nullable(inner) => Ty::nullable(self.resolve(inner)),
            Ty::Range(kind, elem) => {
                Ty::Range(*kind, elem.as_ref().map(|e| Box::new(self.resolve(e))))
            }
            Ty::CheckedOverflow(inner) => Ty::CheckedOverflow(Box::new(self.resolve(inner))),
            Ty::Variant { arms, open_var } => {
                let mut merged = arms.clone();
                if let Some(oid) = open_var {
                    if let Some(extra) = self.open_variant_arms.get(oid) {
                        for (k, v) in extra {
                            merged.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                }
                let resolved_arms = merged
                    .into_iter()
                    .map(|(k, v)| (k, v.map(|t| self.resolve(&t))))
                    .collect();
                Ty::Variant {
                    arms: resolved_arms,
                    open_var: *open_var,
                }
            }
            Ty::Concrete(_) => ty.clone(),
        }
    }

    fn occurs(&self, id: u32, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Var(other) | Ty::IntLit(other) | Ty::FloatLit(other) => other == id,
            Ty::Vec(inner) | Ty::RawVal(inner) | Ty::Nullable(inner) | Ty::CheckedOverflow(inner) => {
                self.occurs(id, &inner)
            }
            Ty::Map(k, v) => self.occurs(id, &k) || self.occurs(id, &v),
            Ty::Range(_, Some(e)) => self.occurs(id, &e),
            Ty::Variant { arms, .. } => arms
                .values()
                .any(|v| v.as_ref().is_some_and(|t| self.occurs(id, t))),
            Ty::Concrete(_) | Ty::Range(_, None) => false,
        }
    }

    /// Adds/merges a tag arm into an open variant row variable, unifying conflicting payloads.
    fn add_open_variant_arm(
        &mut self,
        open_id: u32,
        tag: String,
        payload: Option<Ty>,
    ) -> Result<(), ()> {
        let existing = self
            .open_variant_arms
            .get(&open_id)
            .and_then(|m| m.get(&tag).cloned());
        match existing {
            Some(prev) => match (prev, payload) {
                (None, None) => Ok(()),
                (Some(a), Some(b)) => {
                    let u = self.unify_exact(&a, &b)?;
                    self.open_variant_arms
                        .entry(open_id)
                        .or_default()
                        .insert(tag, Some(u));
                    Ok(())
                }
                _ => Err(()),
            },
            None => {
                self.open_variant_arms
                    .entry(open_id)
                    .or_default()
                    .insert(tag, payload);
                Ok(())
            }
        }
    }

    /// Standard HM exact unification (no implicit widening).
    fn unify_exact(&mut self, a: &Ty, b: &Ty) -> Result<Ty, ()> {
        let a = self.resolve(a);
        let b = self.resolve(b);
        if a == b {
            return Ok(a);
        }
        match (a, b) {
            (Ty::Var(id), other) | (other, Ty::Var(id)) => {
                if self.occurs(id, &other) {
                    return Err(());
                }
                self.bindings.insert(id, other.clone());
                Ok(other)
            }
            (Ty::IntLit(id), Ty::Concrete(HirType::Int(k)))
            | (Ty::Concrete(HirType::Int(k)), Ty::IntLit(id)) => {
                let res = Ty::Concrete(HirType::Int(k));
                self.bindings.insert(id, res.clone());
                Ok(res)
            }
            (Ty::IntLit(a_id), Ty::IntLit(b_id)) => {
                self.bindings.insert(a_id, Ty::IntLit(b_id));
                Ok(Ty::IntLit(b_id))
            }
            (Ty::FloatLit(id), Ty::Concrete(HirType::Float(k)))
            | (Ty::Concrete(HirType::Float(k)), Ty::FloatLit(id)) => {
                let res = Ty::Concrete(HirType::Float(k));
                self.bindings.insert(id, res.clone());
                Ok(res)
            }
            (Ty::FloatLit(a_id), Ty::FloatLit(b_id)) => {
                self.bindings.insert(a_id, Ty::FloatLit(b_id));
                Ok(Ty::FloatLit(b_id))
            }
            (Ty::Vec(ia), Ty::Vec(ib)) => Ok(Ty::Vec(Box::new(self.unify_exact(&ia, &ib)?))),
            (Ty::Map(ka, va), Ty::Map(kb, vb)) => {
                let k = self.unify_exact(&ka, &kb)?;
                let v = self.unify_exact(&va, &vb)?;
                Ok(Ty::Map(Box::new(k), Box::new(v)))
            }
            (Ty::RawVal(ia), Ty::RawVal(ib)) => {
                Ok(Ty::RawVal(Box::new(self.unify_exact(&ia, &ib)?)))
            }
            (Ty::Nullable(ia), Ty::Nullable(ib)) => {
                Ok(Ty::nullable(self.unify_exact(&ia, &ib)?))
            }
            (Ty::Range(ka, ea), Ty::Range(kb, eb)) if ka == kb => match (ea, eb) {
                (None, None) => Ok(Ty::Range(ka, None)),
                (Some(ta), Some(tb)) => Ok(Ty::Range(ka, Some(Box::new(self.unify_exact(&ta, &tb)?)))),
                _ => Err(()),
            },
            (Ty::CheckedOverflow(ia), Ty::CheckedOverflow(ib)) => {
                let inner = self.unify_exact(&ia, &ib)?;
                Ok(Ty::CheckedOverflow(Box::new(inner)))
            }
            (
                Ty::Variant {
                    arms: arms_a,
                    open_var: oa,
                },
                Ty::Variant {
                    arms: arms_b,
                    open_var: ob,
                },
            ) => {
                let mut merged = arms_a.clone();
                for (tag, pb) in &arms_b {
                    if let Some(pa) = merged.get(tag).cloned() {
                        match (pa, pb) {
                            (None, None) => {}
                            (Some(ta), Some(tb)) => {
                                let u = self.unify_exact(&ta, tb)?;
                                merged.insert(tag.clone(), Some(u));
                            }
                            _ => return Err(()),
                        }
                    } else if oa.is_some() {
                        merged.insert(tag.clone(), pb.clone());
                    } else {
                        return Err(());
                    }
                }
                for tag in arms_a.keys() {
                    if !arms_b.contains_key(tag) && ob.is_none() {
                        return Err(());
                    }
                }
                if let Some(id_a) = oa {
                    self.open_variant_arms.insert(id_a, merged.clone());
                }
                if let Some(id_b) = ob {
                    self.open_variant_arms.insert(id_b, merged.clone());
                }
                Ok(Ty::Variant {
                    arms: merged,
                    open_var: oa.or(ob),
                })
            }
            _ => Err(()),
        }
    }

    /// Finalizes a `Ty` to a concrete `HirType` after solving, defaulting unresolved numeric
    /// literal variables to `Int` (`i64`) / `Float` (`f64`).
    fn finalize(&self, ty: &Ty) -> Result<HirType, String> {
        match self.resolve(ty) {
            Ty::Concrete(h) => Ok(h),
            Ty::IntLit(_) => Ok(HirType::Int(IntKind::I64)),
            Ty::FloatLit(_) => Ok(HirType::Float(FloatKind::F64)),
            Ty::Vec(inner) => Ok(HirType::Vec(Box::new(self.finalize(&inner)?))),
            Ty::Map(k, v) => Ok(HirType::Map(
                Box::new(self.finalize(&k)?),
                Box::new(self.finalize(&v)?),
            )),
            Ty::RawVal(inner) => Ok(HirType::RawVal(Box::new(self.finalize(&inner)?))),
            Ty::Nullable(inner) => Ok(HirType::nullable(self.finalize(&inner)?)),
            Ty::Range(kind, elem) => {
                let c_elem = match elem {
                    Some(e) => Some(Box::new(self.finalize(&e)?)),
                    None => None,
                };
                Ok(HirType::Range(kind, c_elem))
            }
            Ty::CheckedOverflow(inner) => Ok(HirType::CheckedOverflow(Box::new(
                self.finalize(&inner)?,
            ))),
            Ty::Variant { arms, .. } => {
                let mut concrete_arms = BTreeMap::new();
                for (tag, payload) in arms {
                    let cp = match payload {
                        Some(t) => Some(self.finalize(&t)?),
                        None => None,
                    };
                    concrete_arms.insert(tag, cp);
                }
                Ok(HirType::Variant(concrete_arms))
            }
            Ty::Var(id) => Err(format!("could not infer concrete type for ?T{id}")),
        }
    }

    fn format_ty(&self, ty: &Ty) -> String {
        match self.resolve(ty) {
            Ty::Concrete(h) => h.to_string(),
            Ty::Var(id) => format!("?T{id}"),
            Ty::IntLit(_) => "{integer}".to_string(),
            Ty::FloatLit(_) => "{float}".to_string(),
            Ty::Vec(inner) => format!("Vec[{}]", self.format_ty(&inner)),
            Ty::Map(k, v) => format!("Map[{}, {}]", self.format_ty(&k), self.format_ty(&v)),
            Ty::RawVal(inner) => format!("RawVal[{}]", self.format_ty(&inner)),
            Ty::Nullable(inner) => format!("{}?", self.format_ty(&inner)),
            Ty::Range(kind, None) => kind.to_string(),
            Ty::Range(kind, Some(e)) => format!("{kind}[{}]", self.format_ty(&e)),
            Ty::CheckedOverflow(inner) => format!("[#Ok({}) | #Overflow]", self.format_ty(&inner)),
            Ty::Variant { arms, open_var } => {
                let mut parts: Vec<String> = arms
                    .iter()
                    .map(|(tag, p)| match p {
                        Some(t) => format!("#{tag}({})", self.format_ty(t)),
                        None => format!("#{tag}"),
                    })
                    .collect();
                if open_var.is_some() {
                    parts.push("..r".to_string());
                }
                format!("[{}]", parts.join(" | "))
            }
        }
    }
}

/// Intermediate typed expression holding pre-finalization `Ty` values.
#[derive(Debug, Clone)]
struct TypedBlock {
    stmts: Vec<TypedStmt>,
    tail: Option<Box<TypedExpr>>,
    ty: Ty,
    span: Span,
}

#[derive(Debug, Clone)]
enum TypedStmt {
    Let {
        id: LocalId,
        name: String,
        is_mut: bool,
        ty: Ty,
        value: TypedExpr,
        span: Span,
    },
    Assign {
        id: LocalId,
        name: String,
        target_ty: Ty,
        value: TypedExpr,
        span: Span,
    },
    IndexAssign {
        target_id: LocalId,
        target_name: String,
        target_ty: Ty,
        index: TypedExpr,
        index_expected: Ty,
        value: TypedExpr,
        value_expected: Ty,
        span: Span,
    },
    While {
        cond: TypedExpr,
        body: TypedBlock,
        span: Span,
    },
    ForRange {
        var_id: LocalId,
        var_name: String,
        var_ty: Ty,
        start: TypedExpr,
        end: TypedExpr,
        inclusive: bool,
        body: TypedBlock,
        span: Span,
    },
    ForCollection {
        var_id: LocalId,
        var_name: String,
        var_ty: Ty,
        iter: TypedExpr,
        body: TypedBlock,
        span: Span,
    },
    Expr(TypedExpr),
}

#[derive(Debug, Clone)]
struct TypedVariantArm {
    tag: String,
    binding: Option<(LocalId, String, Ty)>,
    body: TypedExpr,
}

#[derive(Debug, Clone)]
struct TypedCallArg {
    expr: TypedExpr,
    param_ty: Ty,
    mut_local: Option<LocalId>,
}

#[derive(Debug, Clone)]
struct TypedExpr {
    kind: TypedExprKind,
    ty: Ty,
    span: Span,
}

#[derive(Debug, Clone)]
enum TypedExprKind {
    IntLit {
        neg: bool,
        raw: u128,
    },
    FloatLit(f64),
    BoolLit(bool),
    CharLit(char),
    StrLit(String),
    BytesLit(Vec<u8>),
    NullLit,
    UnitLit,
    Local(LocalId, String),
    Coalesce {
        lhs: Box<TypedExpr>,
        rhs: Box<TypedExpr>,
        target_ty: Ty,
    },
    MakeRange {
        kind: RangeKind,
        start: Option<Box<TypedExpr>>,
        end: Option<Box<TypedExpr>>,
        elem_ty: Option<Ty>,
    },
    MakeVariant {
        tag: String,
        payload: Option<(Box<TypedExpr>, Ty)>,
    },
    StrConcat {
        lhs: Box<TypedExpr>,
        rhs: Box<TypedExpr>,
    },
    ToStr(Box<TypedExpr>),
    Hash(Box<TypedExpr>),
    Index {
        receiver: Box<TypedExpr>,
        index: Box<TypedExpr>,
        index_expected: Ty,
    },
    FieldAccess {
        receiver: Box<TypedExpr>,
        field: String,
    },
    Try {
        scrutinee: Box<TypedExpr>,
        ok_ty: Ty,
        target_ret_ty: Ty,
    },
    CtorCall {
        op: CtorOp,
        args: Vec<(TypedExpr, Ty)>,
    },
    MethodCall {
        receiver: Box<TypedExpr>,
        op: ReadMethodOp,
        args: Vec<(TypedExpr, Ty)>,
    },
    MutMethodCall {
        target_id: LocalId,
        target_name: String,
        target_ty: Ty,
        op: MutMethodOp,
        args: Vec<(TypedExpr, Ty)>,
    },
    TestingAssert {
        cond: Box<TypedExpr>,
        msg: Option<Box<TypedExpr>>,
    },
    TestingAssertEq {
        actual: Box<TypedExpr>,
        expected: Box<TypedExpr>,
        operand_ty: Ty,
        negate: bool,
    },
    TestingFail {
        msg: Box<TypedExpr>,
    },
    TestingRcStats {
        body: TypedBlock,
    },
    TestingAssertNoLeaks {
        body: TypedBlock,
    },
    TestingExpectExit {
        expected_code: Box<TypedExpr>,
        thunk_id: u32,
    },
    Unary {
        op: HirUnaryOp,
        expr: Box<TypedExpr>,
    },
    Binary {
        op: HirBinaryOp,
        lhs: Box<TypedExpr>,
        rhs: Box<TypedExpr>,
        operand_ty: Ty,
    },
    TruncCast {
        to: HirType,
        expr: Box<TypedExpr>,
    },
    TryCast {
        to: HirType,
        expr: Box<TypedExpr>,
    },
    Call {
        callee: FnId,
        callee_name: String,
        args: Vec<TypedCallArg>,
    },
    CallIntrinsic {
        intrinsic: Intrinsic,
        args: Vec<TypedExpr>,
    },
    Block(TypedBlock),
    If {
        cond: Box<TypedExpr>,
        then_block: TypedBlock,
        else_branch: Option<Box<TypedExpr>>,
    },
    MatchChecked {
        scrutinee: Box<TypedExpr>,
        ok_binding: Option<(LocalId, String, Ty)>,
        ok_body: Box<TypedExpr>,
        overflow_body: Box<TypedExpr>,
    },
    MatchVariant {
        scrutinee: Box<TypedExpr>,
        arms: Vec<TypedVariantArm>,
        default_arm: Option<(Option<(LocalId, String)>, Box<TypedExpr>)>,
    },
    MatchNullable {
        scrutinee: Box<TypedExpr>,
        null_body: Box<TypedExpr>,
        some_binding: Option<(LocalId, String, Ty)>,
        some_body: Box<TypedExpr>,
    },
    MatchScalar {
        scrutinee: Box<TypedExpr>,
        arms: Vec<(TypedExpr, TypedExpr)>,
        default_arm: Option<(Option<(LocalId, String)>, Box<TypedExpr>)>,
    },
    Loop {
        body: TypedBlock,
    },
    Break {
        value: Option<Box<TypedExpr>>,
        target_ty: Ty,
    },
    Continue,
    Return {
        value: Option<Box<TypedExpr>>,
        target_ty: Ty,
    },
}

struct FnSig {
    id: FnId,
    name: String,
    is_pub: bool,
    is_effectful: bool,
    effect_ceiling: Option<EffectSet>,
    params: Vec<(LocalId, String, bool, Ty)>,
    ret_ty: Ty,
    span: Span,
}

#[derive(Clone)]
struct LocalBinding {
    id: LocalId,
    name: String,
    is_mut: bool,
    ty: Ty,
}

struct LoopContext {
    break_ty: Option<Ty>,
    saw_break: bool,
}

struct ShadowWarningCandidate {
    outer_id: LocalId,
    name: String,
    shadow_span: Span,
    inner_scope_depth: usize,
}

struct TypeChecker<'a> {
    subst: TypeSubst,
    diags: &'a mut DiagnosticBag,
    fn_sigs: Vec<FnSig>,
    fn_by_name: HashMap<String, FnId>,
    /// Modules imported via `use` (maps short name -> full path).
    imported_modules: HashMap<String, Vec<String>>,
    /// Per-function direct effects & outgoing calls for inter-procedural effect inference.
    direct_effects: Vec<EffectSet>,
    call_graph: Vec<Vec<(FnId, Span)>>,
    /// Lifted `testing.expect_exit` thunk bodies to be materialized alongside user functions.
    expect_exit_thunks: Vec<(TypedBlock, Span)>,

    // Per-function checking state
    cur_fn_idx: usize,
    cur_ret_ty: Ty,
    next_local_id: u32,
    scopes: Vec<HashMap<String, LocalBinding>>,
    loops: Vec<LoopContext>,
    /// Tracks outer `mut` variables shadowed in an inner block so we warn if used later.
    shadow_candidates: Vec<ShadowWarningCandidate>,
    outer_mut_used_after_shadow: HashSet<LocalId>,
}

/// Runs Stage 2 HM type & effect inference and produces Stage 3 concrete Typed HIR.
pub fn check_program(program: &ast::Program, diags: &mut DiagnosticBag) -> HirProgram {
    let mut checker = TypeChecker {
        subst: TypeSubst::default(),
        diags,
        fn_sigs: Vec::new(),
        fn_by_name: HashMap::new(),
        imported_modules: HashMap::new(),
        direct_effects: Vec::new(),
        call_graph: Vec::new(),
        expect_exit_thunks: Vec::new(),
        cur_fn_idx: 0,
        cur_ret_ty: Ty::unit(),
        next_local_id: 0,
        scopes: Vec::new(),
        loops: Vec::new(),
        shadow_candidates: Vec::new(),
        outer_mut_used_after_shadow: HashSet::new(),
    };
    // Built-in stdlib namespaces available directly or via `use std::io` / `use std::testing`.
    checker
        .imported_modules
        .insert("io".to_string(), vec!["std".to_string(), "io".to_string()]);
    checker.imported_modules.insert(
        "testing".to_string(),
        vec!["std".to_string(), "testing".to_string()],
    );
    checker.run(program)
}

impl<'a> TypeChecker<'a> {
    fn run(&mut self, program: &ast::Program) -> HirProgram {
        // Pass 1: Collect imports and function signatures.
        let mut fn_asts: Vec<&ast::FnDecl> = Vec::new();
        for item in &program.items {
            match item {
                ast::Item::Use(u) => {
                    let parts: Vec<String> = u.path.iter().map(|s| s.node.clone()).collect();
                    if u.group.is_empty() {
                        let alias = u
                            .alias
                            .as_ref()
                            .map(|a| a.node.clone())
                            .unwrap_or_else(|| parts.last().cloned().unwrap_or_default());
                        self.imported_modules.insert(alias, parts);
                    } else {
                        for item in &u.group {
                            let mut full = parts.clone();
                            full.push(item.name.node.clone());
                            let alias = item
                                .alias
                                .as_ref()
                                .map(|a| a.node.clone())
                                .unwrap_or_else(|| item.name.node.clone());
                            self.imported_modules.insert(alias, full);
                        }
                    }
                }
                ast::Item::Fn(f) => {
                    if self.fn_by_name.contains_key(&f.name.node) {
                        self.diags.error(
                            "E_DUPLICATE_FN",
                            format!("duplicate function definition `{}`", f.name.node),
                            f.name.span,
                        );
                        continue;
                    }
                    let id = FnId(self.fn_sigs.len() as u32);
                    let is_effectful = f.effect.is_some();
                    let effect_ceiling = f.effect.as_ref().and_then(|e| {
                        e.explicit_tags.as_ref().map(|tags| {
                            let mut set = BTreeSet::new();
                            for tag in tags {
                                if let Some(et) = EffectTag::from_name(&tag.node) {
                                    set.insert(et);
                                } else {
                                    self.diags.error(
                                        "E_UNKNOWN_EFFECT",
                                        format!("unknown effect tag `{}`", tag.node),
                                        tag.span,
                                    );
                                }
                            }
                            set
                        })
                    });

                    let mut seen_params = HashSet::new();
                    let mut params = Vec::new();
                    let mut local_counter = 0u32;
                    for p in &f.params {
                        if !seen_params.insert(p.name.node.clone()) {
                            self.diags.error(
                                "E_DUPLICATE_BINDING",
                                format!("duplicate parameter `{}`", p.name.node),
                                p.name.span,
                            );
                        }
                        let ty = match &p.ty {
                            Some(te) => self.resolve_type_expr(te),
                            None => self.subst.fresh_var(),
                        };
                        params.push((LocalId(local_counter), p.name.node.clone(), p.is_mut, ty));
                        local_counter += 1;
                    }

                    let ret_ty = match &f.ret_type {
                        Some(te) => self.resolve_type_expr(te),
                        None => self.subst.fresh_var(),
                    };

                    self.fn_by_name.insert(f.name.node.clone(), id);
                    self.fn_sigs.push(FnSig {
                        id,
                        name: f.name.node.clone(),
                        is_pub: f.is_pub,
                        is_effectful,
                        effect_ceiling,
                        params,
                        ret_ty,
                        span: f.span,
                    });
                    self.direct_effects.push(EffectSet::new());
                    self.call_graph.push(Vec::new());
                    fn_asts.push(f);
                }
            }
        }

        // Pass 2: Typecheck every function body and collect constraints & effects.
        let mut typed_bodies: Vec<TypedBlock> = Vec::with_capacity(fn_asts.len());
        for (idx, f_ast) in fn_asts.iter().enumerate() {
            self.cur_fn_idx = idx;
            self.cur_ret_ty = self.fn_sigs[idx].ret_ty.clone();
            self.next_local_id = self.fn_sigs[idx].params.len() as u32;
            self.scopes.clear();
            self.loops.clear();
            self.shadow_candidates.clear();
            self.outer_mut_used_after_shadow.clear();

            self.push_scope();
            let params_clone = self.fn_sigs[idx].params.clone();
            for (id, name, is_mut, ty) in params_clone {
                self.scopes[0].insert(
                    name.clone(),
                    LocalBinding {
                        id,
                        name,
                        is_mut,
                        ty,
                    },
                );
            }

            let body = self.check_block(&f_ast.body, Some(&self.cur_ret_ty.clone()));
            let body_ty = body.ty.clone();
            let expected_ret = self.cur_ret_ty.clone();
            if self.is_never(&body_ty)
                && matches!(self.subst.resolve(&expected_ret), Ty::Var(_))
            {
                let _ = self.subst.unify_exact(&expected_ret, &Ty::never());
            } else {
                self.coerce_or_error(&body_ty, &expected_ret, f_ast.body.span);
            }

            self.pop_scope();
            self.emit_shadow_warnings();
            typed_bodies.push(body);
        }

        // Pass 3: Inter-procedural effect propagation (fixed-point) + purity/ceiling verification.
        let mut inferred_effects = self.direct_effects.clone();
        loop {
            let mut changed = false;
            for (f_idx, callees) in self.call_graph.iter().enumerate() {
                for &(callee_id, _) in callees {
                    let callee_effs = inferred_effects[callee_id.0 as usize].clone();
                    for eff in callee_effs {
                        if inferred_effects[f_idx].insert(eff) {
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }

        for (idx, sig) in self.fn_sigs.iter().enumerate() {
            if let Some(ceiling) = &sig.effect_ceiling {
                for eff in &inferred_effects[idx] {
                    if !ceiling.contains(eff) {
                        self.diags.error(
                            "E_EFFECT_CEILING",
                            format!(
                                "function `{}` infers effect `{eff}`, which is not allowed by its declared `effect<...>` ceiling",
                                sig.name
                            ),
                            sig.span,
                        );
                    }
                }
            }
        }

        // Pass 4: Materialize concrete Typed HIR (finalizing HM vars, inserting explicit Widen
        // nodes, validating literal ranges, and checking `main`'s signature).
        let mut hir_fns = Vec::with_capacity(self.fn_sigs.len());
        let mut main_fn = None;

        for (idx, body) in typed_bodies.into_iter().enumerate() {
            let sig_id = self.fn_sigs[idx].id;
            let sig_name = self.fn_sigs[idx].name.clone();
            let sig_is_pub = self.fn_sigs[idx].is_pub;
            let sig_is_effectful = self.fn_sigs[idx].is_effectful;
            let sig_params = self.fn_sigs[idx].params.clone();
            let sig_ret_ty = self.fn_sigs[idx].ret_ty.clone();
            let sig_span = self.fn_sigs[idx].span;

            let mut hir_params = Vec::with_capacity(sig_params.len());
            for (id, name, is_mut, ty) in &sig_params {
                let concrete = self.finalize_or_error(ty, sig_span);
                hir_params.push(HirParam {
                    id: *id,
                    name: name.clone(),
                    is_mut: *is_mut,
                    ty: concrete,
                });
            }
            let ret_ty = self.finalize_or_error(&sig_ret_ty, sig_span);
            let hir_body = self.materialize_block(body, Some(&ret_ty));

            if sig_name == "main" {
                main_fn = Some(sig_id);
                if !hir_params.is_empty() {
                    self.diags.error(
                        "E_INVALID_MAIN_SIG",
                        "`main` parameters (such as `args: Vec[Str]`) are not yet supported in Sprint 1; use `fn main()` or `effect fn main()`",
                        sig_span,
                    );
                }
                let valid_main_ret = matches!(
                    ret_ty,
                    HirType::Unit
                        | HirType::Never
                        | HirType::Int(IntKind::I32)
                        | HirType::Int(IntKind::I64)
                ) || matches!(
                    &ret_ty,
                    HirType::Variant(arms) if matches!(arms.get("Ok"), Some(Some(HirType::Unit)))
                );
                if !valid_main_ret {
                    self.diags.error(
                        "E_INVALID_MAIN_RETURN",
                        format!(
                            "`main` must return `Unit`, `i32`, `Int`, or `[#Ok(()) | ..]`, found `{ret_ty}`"
                        ),
                        sig_span,
                    );
                }
            }

            hir_fns.push(HirFunction {
                id: sig_id,
                name: sig_name,
                is_pub: sig_is_pub,
                is_effectful: sig_is_effectful,
                effects: inferred_effects[idx].clone(),
                params: hir_params,
                ret_ty,
                body: hir_body,
                span: sig_span,
            });
        }

        let raw_thunks = std::mem::take(&mut self.expect_exit_thunks);
        let mut hir_thunks = Vec::with_capacity(raw_thunks.len());
        for (idx, (tbody, tspan)) in raw_thunks.into_iter().enumerate() {
            let hbody = self.materialize_block(tbody, None);
            let ret_ty = hbody.ty.clone();
            hir_thunks.push(HirFunction {
                id: FnId((hir_fns.len() + idx) as u32),
                name: format!("__bf_expect_exit_thunk_{idx}"),
                is_pub: false,
                is_effectful: true,
                effects: EffectSet::new(),
                params: Vec::new(),
                ret_ty,
                body: hbody,
                span: tspan,
            });
        }

        let program = HirProgram {
            functions: hir_fns,
            main_fn,
            expect_exit_thunks: hir_thunks,
        };
        aliasing::check_program_aliasing(&program, self.diags);
        program
    }

    fn resolve_type_expr(&mut self, te: &ast::TypeExpr) -> Ty {
        match &te.kind {
            ast::TypeExprKind::Unit => Ty::unit(),
            ast::TypeExprKind::Nullable(inner) => {
                let inner_ty = self.resolve_type_expr(inner);
                Ty::nullable(inner_ty)
            }
            ast::TypeExprKind::Named { path, args } => {
                let name = path.last().map(|s| s.as_str()).unwrap_or("");
                match name {
                    "Vec" => {
                        if args.len() != 1 {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                format!("`Vec` expects 1 type argument, found {}", args.len()),
                                te.span,
                            );
                            return Ty::Vec(Box::new(self.subst.fresh_var()));
                        }
                        let elem = self.resolve_type_expr(&args[0]);
                        return Ty::Vec(Box::new(elem));
                    }
                    "Map" => {
                        if args.len() != 2 {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                format!("`Map` expects 2 type arguments, found {}", args.len()),
                                te.span,
                            );
                            return Ty::Map(
                                Box::new(self.subst.fresh_var()),
                                Box::new(self.subst.fresh_var()),
                            );
                        }
                        let k = self.resolve_type_expr(&args[0]);
                        let v = self.resolve_type_expr(&args[1]);
                        return Ty::Map(Box::new(k), Box::new(v));
                    }
                    "RawVal" => {
                        if args.len() != 1 {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                format!("`RawVal` expects 1 type argument, found {}", args.len()),
                                te.span,
                            );
                            return Ty::RawVal(Box::new(self.subst.fresh_var()));
                        }
                        let elem = self.resolve_type_expr(&args[0]);
                        return Ty::RawVal(Box::new(elem));
                    }
                    "Range" | "RangeInclusive" | "RangeFrom" | "RangeTo" | "RangeToInclusive" => {
                        let kind = match name {
                            "Range" => RangeKind::HalfOpen,
                            "RangeInclusive" => RangeKind::Inclusive,
                            "RangeFrom" => RangeKind::From,
                            "RangeTo" => RangeKind::To,
                            _ => RangeKind::ToInclusive,
                        };
                        let elem = if args.len() == 1 {
                            self.resolve_type_expr(&args[0])
                        } else {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                format!("`{name}` expects 1 type argument, found {}", args.len()),
                                te.span,
                            );
                            self.subst.fresh_var()
                        };
                        return Ty::Range(kind, Some(Box::new(elem)));
                    }
                    "RangeFull" => return Ty::Range(RangeKind::Full, None),
                    _ => {}
                }
                if !args.is_empty() {
                    self.diags.error(
                        "E_UNSUPPORTED_TYPE_ARGS",
                        format!("type `{name}` does not take type arguments"),
                        te.span,
                    );
                }
                match name {
                    "Int" | "i64" => Ty::int(IntKind::I64),
                    "Float" | "f64" => Ty::float(FloatKind::F64),
                    "i8" => Ty::int(IntKind::I8),
                    "i16" => Ty::int(IntKind::I16),
                    "i32" => Ty::int(IntKind::I32),
                    "i128" => Ty::int(IntKind::I128),
                    "isize" => Ty::int(IntKind::Isize),
                    "u8" => Ty::int(IntKind::U8),
                    "u16" => Ty::int(IntKind::U16),
                    "u32" => Ty::int(IntKind::U32),
                    "u64" => Ty::int(IntKind::U64),
                    "u128" => Ty::int(IntKind::U128),
                    "usize" => Ty::int(IntKind::Usize),
                    "f32" => Ty::float(FloatKind::F32),
                    "Bool" => Ty::bool(),
                    "Char" => Ty::char(),
                    "Str" => Ty::str(),
                    "Bytes" => Ty::bytes(),
                    "RcStats" => Ty::rc_stats(),
                    "Unit" => Ty::unit(),
                    "Never" => Ty::never(),
                    _ => {
                        self.diags.error(
                            "E_UNKNOWN_TYPE",
                            format!("unknown type `{}`", path.join("::")),
                            te.span,
                        );
                        self.subst.fresh_var()
                    }
                }
            }
            ast::TypeExprKind::Variant { arms } => {
                // Keep `[#Ok(T) | #Overflow]` as `CheckedOverflow` when exactly those 2 arms
                // appear, preserving Sprint 1 golden snapshots; all other tag sets use `Ty::Variant`.
                let mut map = BTreeMap::new();
                for arm in arms {
                    let payload = if arm.payload.is_empty() {
                        None
                    } else if arm.payload.len() == 1 {
                        Some(self.resolve_type_expr(&arm.payload[0]))
                    } else {
                        self.diags.error(
                            "E_UNSUPPORTED_VARIANT_TYPE",
                            "multi-element variant payloads are implemented in Sprint 3",
                            arm.span,
                        );
                        Some(self.resolve_type_expr(&arm.payload[0]))
                    };
                    map.insert(arm.tag.clone(), payload);
                }
                if map.len() == 2
                    && matches!(map.get("Overflow"), Some(None))
                    && let Some(Some(ok_ty)) = map.get("Ok")
                {
                    return Ty::CheckedOverflow(Box::new(ok_ty.clone()));
                }
                Ty::Variant {
                    arms: map,
                    open_var: None,
                }
            }
            ast::TypeExprKind::Fn { .. } => {
                self.diags.error(
                    "E_UNSUPPORTED_TYPE",
                    "first-class function types are implemented in Sprint 4",
                    te.span,
                );
                self.subst.fresh_var()
            }
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        let popped_depth = self.scopes.len().saturating_sub(1);
        self.scopes.pop();
        // Keep shadow candidates whose inner scope just closed so we detect subsequent outer uses.
        let _ = popped_depth;
    }

    fn alloc_local(&mut self, name: String, is_mut: bool, ty: Ty, span: Span) -> LocalId {
        let depth = self.scopes.len().saturating_sub(1);
        // Check if shadowing an outer `mut` binding in a strictly inner block (LANGUAGE.md §2.4).
        if depth > 0 {
            for scope in self.scopes[..depth].iter().rev() {
                if let Some(outer) = scope.get(&name) {
                    if outer.is_mut {
                        self.shadow_candidates.push(ShadowWarningCandidate {
                            outer_id: outer.id,
                            name: name.clone(),
                            shadow_span: span,
                            inner_scope_depth: depth,
                        });
                    }
                    break;
                }
            }
        }
        let id = LocalId(self.next_local_id);
        self.next_local_id += 1;
        let binding = LocalBinding {
            id,
            name: name.clone(),
            is_mut,
            ty,
        };
        if let Some(cur) = self.scopes.last_mut() {
            cur.insert(name, binding);
        }
        id
    }

    fn lookup_local(&mut self, name: &str) -> Option<LocalBinding> {
        let cur_depth = self.scopes.len().saturating_sub(1);
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                // If we reference an outer `mut` binding after an inner scope shadowed it,
                // mark it live-after-shadow so we emit `W_SHADOW_OUTER_MUT`.
                for cand in &self.shadow_candidates {
                    if cand.outer_id == b.id && cur_depth < cand.inner_scope_depth {
                        self.outer_mut_used_after_shadow.insert(b.id);
                    }
                }
                return Some(b.clone());
            }
        }
        None
    }

    fn emit_shadow_warnings(&mut self) {
        for cand in &self.shadow_candidates {
            if self.outer_mut_used_after_shadow.contains(&cand.outer_id) {
                self.diags.warning(
                    "W_SHADOW_OUTER_MUT",
                    format!(
                        "`let {}` in inner block shadows outer `mut {}` which remains used afterwards; did you mean `{} = ...`?",
                        cand.name, cand.name, cand.name
                    ),
                    cand.shadow_span,
                );
            }
        }
    }

    fn check_block(&mut self, block: &ast::Block, expected: Option<&Ty>) -> TypedBlock {
        self.push_scope();
        let mut stmts = Vec::with_capacity(block.stmts.len());
        let mut diverged = false;

        for stmt in &block.stmts {
            let ts = self.check_stmt(stmt);
            if matches!(&ts, TypedStmt::Expr(e) if self.is_never(&e.ty)) {
                diverged = true;
            }
            stmts.push(ts);
        }

        let (tail, block_ty) = if let Some(tail_ast) = &block.tail_expr {
            let tail_expr = self.check_expr(tail_ast, expected);
            let ty = if diverged {
                Ty::never()
            } else {
                tail_expr.ty.clone()
            };
            (Some(Box::new(tail_expr)), ty)
        } else {
            let ty = if diverged { Ty::never() } else { Ty::unit() };
            (None, ty)
        };

        self.pop_scope();
        TypedBlock {
            stmts,
            tail,
            ty: block_ty,
            span: block.span,
        }
    }

    fn check_stmt(&mut self, stmt: &ast::Stmt) -> TypedStmt {
        match &stmt.kind {
            ast::StmtKind::Let {
                is_mut,
                name,
                ty,
                value,
            } => {
                let expected = ty.as_ref().map(|t| self.resolve_type_expr(t));
                let val_expr = self.check_expr(value, expected.as_ref());
                let binding_ty = if let Some(exp) = expected {
                    self.coerce_or_error(&val_expr.ty, &exp, value.span);
                    exp
                } else {
                    val_expr.ty.clone()
                };
                let id = self.alloc_local(name.node.clone(), *is_mut, binding_ty.clone(), name.span);
                TypedStmt::Let {
                    id,
                    name: name.node.clone(),
                    is_mut: *is_mut,
                    ty: binding_ty,
                    value: val_expr,
                    span: stmt.span,
                }
            }
            ast::StmtKind::Assign { target, value } => {
                if !target.projections.is_empty() {
                    return self.check_index_assign(target, value, stmt.span);
                }
                let binding = self.lookup_local(&target.base.node);
                let (id, target_ty) = match binding {
                    Some(b) => {
                        if !b.is_mut {
                            self.diags.error(
                                "E_IMMUTABLE_ASSIGN",
                                format!(
                                    "cannot assign to immutable binding `{}`; declare it with `let mut {}`",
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
                            format!("cannot assign to undefined variable `{}`", target.base.node),
                            target.base.span,
                        );
                        (LocalId(u32::MAX), self.subst.fresh_var())
                    }
                };
                let val_expr = self.check_expr(value, Some(&target_ty));
                self.coerce_or_error(&val_expr.ty, &target_ty, value.span);
                TypedStmt::Assign {
                    id,
                    name: target.base.node.clone(),
                    target_ty,
                    value: val_expr,
                    span: stmt.span,
                }
            }
            ast::StmtKind::While { cond, body } => {
                let bool_ty = Ty::bool();
                let cond_expr = self.check_expr(cond, Some(&bool_ty));
                self.coerce_or_error(&cond_expr.ty, &bool_ty, cond.span);
                self.loops.push(LoopContext {
                    break_ty: Some(Ty::unit()),
                    saw_break: false,
                });
                let body_block = self.check_block(body, Some(&Ty::unit()));
                self.loops.pop();
                TypedStmt::While {
                    cond: cond_expr,
                    body: body_block,
                    span: stmt.span,
                }
            }
            ast::StmtKind::For {
                pattern,
                iter,
                body,
            } => self.check_for_stmt(pattern, iter, body, stmt.span),
            ast::StmtKind::Expr(e) => TypedStmt::Expr(self.check_expr(e, None)),
        }
    }

    fn check_expr(&mut self, expr: &ast::Expr, expected: Option<&Ty>) -> TypedExpr {
        match &expr.kind {
            ast::ExprKind::IntLit(raw) => {
                let ty = self.check_int_lit_ty(false, *raw, expected);
                TypedExpr {
                    kind: TypedExprKind::IntLit {
                        neg: false,
                        raw: *raw,
                    },
                    ty,
                    span: expr.span,
                }
            }
            ast::ExprKind::FloatLit(val) => {
                let ty = match expected.map(|e| self.subst.resolve(e)) {
                    Some(Ty::Concrete(HirType::Float(k))) => Ty::float(k),
                    _ => self.subst.fresh_float_lit(),
                };
                TypedExpr {
                    kind: TypedExprKind::FloatLit(*val),
                    ty,
                    span: expr.span,
                }
            }
            ast::ExprKind::BoolLit(b) => TypedExpr {
                kind: TypedExprKind::BoolLit(*b),
                ty: Ty::bool(),
                span: expr.span,
            },
            ast::ExprKind::CharLit(c) => TypedExpr {
                kind: TypedExprKind::CharLit(*c),
                ty: Ty::char(),
                span: expr.span,
            },
            ast::ExprKind::StrLit(s) => TypedExpr {
                kind: TypedExprKind::StrLit(s.clone()),
                ty: Ty::str(),
                span: expr.span,
            },
            ast::ExprKind::BytesLit(b) => TypedExpr {
                kind: TypedExprKind::BytesLit(b.clone()),
                ty: Ty::bytes(),
                span: expr.span,
            },
            ast::ExprKind::InterpStr(parts) => self.check_interp_str(parts, expr.span),
            ast::ExprKind::NullLit => {
                let ty = match expected.map(|e| self.subst.resolve(e)) {
                    Some(n @ Ty::Nullable(_)) => n,
                    Some(n @ Ty::Concrete(HirType::Nullable(_))) => n,
                    _ => Ty::nullable(self.subst.fresh_var()),
                };
                TypedExpr {
                    kind: TypedExprKind::NullLit,
                    ty,
                    span: expr.span,
                }
            }
            ast::ExprKind::UnitLit => TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: Ty::unit(),
                span: expr.span,
            },
            ast::ExprKind::TypeRef { path, .. } => {
                self.diags.error(
                    "E_UNEXPECTED_TYPE_REF",
                    format!(
                        "unexpected type name `{}` used as value (expected associated call like `{}.new()`)",
                        path.join("::"),
                        path.join("::")
                    ),
                    expr.span,
                );
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span: expr.span,
                }
            }
            ast::ExprKind::Closure { .. } => {
                self.diags.error(
                    "E_UNSUPPORTED_CLOSURE",
                    "standalone closures are implemented in Sprint 4 (in Sprint 2, closures are supported as arguments to `testing.rc_stats`, `testing.assert_no_leaks`, and `testing.expect_exit`)",
                    expr.span,
                );
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span: expr.span,
                }
            }
            ast::ExprKind::Coalesce { lhs, rhs } => {
                self.check_coalesce_expr(lhs, rhs, expected, expr.span)
            }
            ast::ExprKind::Range {
                start,
                end,
                inclusive,
            } => self.check_range_expr(
                start.as_deref(),
                end.as_deref(),
                *inclusive,
                expected,
                expr.span,
            ),
            ast::ExprKind::Index { receiver, index } => {
                self.check_index_expr(receiver, index, expr.span)
            }
            ast::ExprKind::Try(inner) => self.check_try_expr(inner, expr.span),
            ast::ExprKind::Ident(name) => {
                if let Some(b) = self.lookup_local(name) {
                    TypedExpr {
                        kind: TypedExprKind::Local(b.id, b.name),
                        ty: b.ty,
                        span: expr.span,
                    }
                } else {
                    self.diags.error(
                        "E_UNKNOWN_IDENT",
                        format!("undefined variable `{name}`"),
                        expr.span,
                    );
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span: expr.span,
                    }
                }
            }
            ast::ExprKind::Path(parts) => {
                self.diags.error(
                    "E_UNKNOWN_IDENT",
                    format!("unexpected path expression `{}`", parts.join("::")),
                    expr.span,
                );
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span: expr.span,
                }
            }
            ast::ExprKind::Tag { name, args } => {
                self.check_tag_ctor(name, args, expected, expr.span)
            }
            ast::ExprKind::Unary { op, expr: inner } => match op {
                UnaryOp::Neg => {
                    // Fold `-IntLit` directly so signed MIN literals like `-128: i8` or
                    // `-9223372036854775808: i64` do not overflow the positive literal range.
                    if let ast::ExprKind::IntLit(raw) = inner.kind {
                        let ty = self.check_int_lit_ty(true, raw, expected);
                        return TypedExpr {
                            kind: TypedExprKind::IntLit { neg: true, raw },
                            ty,
                            span: expr.span,
                        };
                    }
                    if let ast::ExprKind::FloatLit(v) = inner.kind {
                        let ty = match expected.map(|e| self.subst.resolve(e)) {
                            Some(Ty::Concrete(HirType::Float(k))) => Ty::float(k),
                            _ => self.subst.fresh_float_lit(),
                        };
                        return TypedExpr {
                            kind: TypedExprKind::FloatLit(-v),
                            ty,
                            span: expr.span,
                        };
                    }
                    let inner_typed = self.check_expr(inner, expected);
                    let resolved = self.subst.resolve(&inner_typed.ty);
                    match &resolved {
                        Ty::Concrete(HirType::Int(k)) if !k.is_signed() => {
                            self.diags.error(
                                "E_UNSIGNED_NEG",
                                format!("cannot apply unary `-` to unsigned type `{k}`"),
                                expr.span,
                            );
                        }
                        Ty::Concrete(h) if !h.is_numeric() && *h != HirType::Never => {
                            self.diags.error(
                                "E_TYPE_MISMATCH",
                                format!("unary `-` requires a signed numeric operand, found `{h}`"),
                                expr.span,
                            );
                        }
                        _ => {}
                    }
                    let ty = inner_typed.ty.clone();
                    TypedExpr {
                        kind: TypedExprKind::Unary {
                            op: HirUnaryOp::Neg,
                            expr: Box::new(inner_typed),
                        },
                        ty,
                        span: expr.span,
                    }
                }
                UnaryOp::Not => {
                    let bool_ty = Ty::bool();
                    let inner_typed = self.check_expr(inner, Some(&bool_ty));
                    self.coerce_or_error(&inner_typed.ty, &bool_ty, inner.span);
                    TypedExpr {
                        kind: TypedExprKind::Unary {
                            op: HirUnaryOp::Not,
                            expr: Box::new(inner_typed),
                        },
                        ty: bool_ty,
                        span: expr.span,
                    }
                }
            },
            ast::ExprKind::Binary { op, lhs, rhs } => self.check_binary(*op, lhs, rhs, expr.span),
            ast::ExprKind::Call {
                callee,
                type_args: _,
                args,
            } => self.check_call(callee, args, expr.span),
            ast::ExprKind::MethodCall {
                receiver,
                method,
                type_args,
                args,
            } => self.check_method_call(receiver, method, type_args, args, expr.span),
            ast::ExprKind::FieldAccess { receiver, field } => {
                self.check_field_access(receiver, field, expr.span)
            }
            ast::ExprKind::Block(b) => {
                let tb = self.check_block(b, expected);
                let ty = tb.ty.clone();
                TypedExpr {
                    kind: TypedExprKind::Block(tb),
                    ty,
                    span: expr.span,
                }
            }
            ast::ExprKind::If {
                cond,
                then_block,
                else_branch,
            } => {
                let bool_ty = Ty::bool();
                let cond_t = self.check_expr(cond, Some(&bool_ty));
                self.coerce_or_error(&cond_t.ty, &bool_ty, cond.span);

                let then_t = self.check_block(then_block, expected);
                if let Some(el_ast) = else_branch {
                    let else_t = self.check_expr(el_ast, expected);
                    let joined = self.join_types(&then_t.ty, &else_t.ty, expr.span);
                    TypedExpr {
                        kind: TypedExprKind::If {
                            cond: Box::new(cond_t),
                            then_block: then_t,
                            else_branch: Some(Box::new(else_t)),
                        },
                        ty: joined,
                        span: expr.span,
                    }
                } else {
                    self.coerce_or_error(&then_t.ty, &Ty::unit(), then_block.span);
                    TypedExpr {
                        kind: TypedExprKind::If {
                            cond: Box::new(cond_t),
                            then_block: then_t,
                            else_branch: None,
                        },
                        ty: Ty::unit(),
                        span: expr.span,
                    }
                }
            }
            ast::ExprKind::IfLet {
                pattern,
                scrutinee,
                then_block,
                else_branch,
            } => self.check_if_let(pattern, scrutinee, then_block, else_branch.as_deref(), expected, expr.span),
            ast::ExprKind::Match { scrutinee, arms } => {
                self.check_match(scrutinee, arms, expected, expr.span)
            }
            ast::ExprKind::Loop { body } => {
                self.loops.push(LoopContext {
                    break_ty: None,
                    saw_break: false,
                });
                let body_t = self.check_block(body, Some(&Ty::unit()));
                let ctx = self.loops.pop().unwrap();
                let ty = if ctx.saw_break {
                    ctx.break_ty.unwrap_or_else(Ty::unit)
                } else {
                    // A `loop` with no `break` diverges (`Never`) per LANGUAGE.md §3.1.
                    Ty::never()
                };
                TypedExpr {
                    kind: TypedExprKind::Loop { body: body_t },
                    ty,
                    span: expr.span,
                }
            }
            ast::ExprKind::Break { value } => {
                if self.loops.is_empty() {
                    self.diags.error(
                        "E_BREAK_OUTSIDE_LOOP",
                        "`break` can only be used inside `loop` or `while`",
                        expr.span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::Break {
                            value: None,
                            target_ty: Ty::unit(),
                        },
                        ty: Ty::never(),
                        span: expr.span,
                    };
                }
                let val_t = value.as_ref().map(|v| self.check_expr(v, None));
                let break_val_ty = val_t.as_ref().map(|v| v.ty.clone()).unwrap_or_else(Ty::unit);
                let prev_ty = self.loops.last().unwrap().break_ty.clone();
                let unified = if let Some(prev) = prev_ty {
                    self.join_types(&prev, &break_val_ty, expr.span)
                } else {
                    break_val_ty.clone()
                };
                let ctx = self.loops.last_mut().unwrap();
                ctx.saw_break = true;
                ctx.break_ty = Some(unified.clone());
                TypedExpr {
                    kind: TypedExprKind::Break {
                        value: val_t.map(Box::new),
                        target_ty: unified,
                    },
                    ty: Ty::never(),
                    span: expr.span,
                }
            }
            ast::ExprKind::Continue => {
                if self.loops.is_empty() {
                    self.diags.error(
                        "E_CONTINUE_OUTSIDE_LOOP",
                        "`continue` can only be used inside `loop` or `while`",
                        expr.span,
                    );
                }
                TypedExpr {
                    kind: TypedExprKind::Continue,
                    ty: Ty::never(),
                    span: expr.span,
                }
            }
            ast::ExprKind::Return { value } => {
                let target_ty = self.cur_ret_ty.clone();
                let val_t = if let Some(v) = value {
                    let vt = self.check_expr(v, Some(&target_ty));
                    self.coerce_or_error(&vt.ty, &target_ty, v.span);
                    Some(Box::new(vt))
                } else {
                    self.coerce_or_error(&Ty::unit(), &target_ty, expr.span);
                    None
                };
                TypedExpr {
                    kind: TypedExprKind::Return {
                        value: val_t,
                        target_ty,
                    },
                    ty: Ty::never(),
                    span: expr.span,
                }
            }
        }
    }

    fn check_int_lit_ty(&mut self, neg: bool, _raw: u128, expected: Option<&Ty>) -> Ty {
        if let Some(exp) = expected {
            match self.subst.resolve(exp) {
                Ty::Concrete(HirType::Int(k)) => {
                    if neg && !k.is_signed() {
                        return self.subst.fresh_int_lit();
                    }
                    return Ty::int(k);
                }
                _ => {}
            }
        }
        self.subst.fresh_int_lit()
    }

    fn check_binary(
        &mut self,
        op: BinaryOp,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        span: Span,
    ) -> TypedExpr {
        let hir_op = match op {
            BinaryOp::Add => HirBinaryOp::Add,
            BinaryOp::Sub => HirBinaryOp::Sub,
            BinaryOp::Mul => HirBinaryOp::Mul,
            BinaryOp::Div => HirBinaryOp::Div,
            BinaryOp::Rem => HirBinaryOp::Rem,
            BinaryOp::Eq => HirBinaryOp::Eq,
            BinaryOp::Ne => HirBinaryOp::Ne,
            BinaryOp::Lt => HirBinaryOp::Lt,
            BinaryOp::Le => HirBinaryOp::Le,
            BinaryOp::Gt => HirBinaryOp::Gt,
            BinaryOp::Ge => HirBinaryOp::Ge,
            BinaryOp::And => HirBinaryOp::And,
            BinaryOp::Or => HirBinaryOp::Or,
        };

        match op {
            BinaryOp::And | BinaryOp::Or => {
                let bool_ty = Ty::bool();
                let l = self.check_expr(lhs, Some(&bool_ty));
                self.coerce_or_error(&l.ty, &bool_ty, lhs.span);
                let r = self.check_expr(rhs, Some(&bool_ty));
                self.coerce_or_error(&r.ty, &bool_ty, rhs.span);
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: hir_op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                        operand_ty: bool_ty.clone(),
                    },
                    ty: bool_ty,
                    span,
                }
            }
            BinaryOp::Add => {
                let l = self.check_expr(lhs, None);
                if matches!(self.subst.resolve(&l.ty), Ty::Concrete(HirType::Str)) {
                    let r = self.check_expr(rhs, Some(&Ty::str()));
                    self.coerce_or_error(&r.ty, &Ty::str(), rhs.span);
                    return TypedExpr {
                        kind: TypedExprKind::StrConcat {
                            lhs: Box::new(l),
                            rhs: Box::new(r),
                        },
                        ty: Ty::str(),
                        span,
                    };
                }
                let r = self.check_expr(rhs, Some(&l.ty));
                let joined = self.join_numeric(&l.ty, &r.ty, span);
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: hir_op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                        operand_ty: joined.clone(),
                    },
                    ty: joined,
                    span,
                }
            }
            BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                let l = self.check_expr(lhs, None);
                let r = self.check_expr(rhs, Some(&l.ty));
                let joined = self.join_numeric(&l.ty, &r.ty, span);
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: hir_op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                        operand_ty: joined.clone(),
                    },
                    ty: joined,
                    span,
                }
            }
            BinaryOp::Eq | BinaryOp::Ne => {
                let l = self.check_expr(lhs, None);
                let r = self.check_expr(rhs, Some(&l.ty));
                let joined = self.join_types(&l.ty, &r.ty, span);
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: hir_op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                        operand_ty: joined,
                    },
                    ty: Ty::bool(),
                    span,
                }
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                let l = self.check_expr(lhs, None);
                let r = self.check_expr(rhs, Some(&l.ty));
                let joined = self.join_types(&l.ty, &r.ty, span);
                let resolved = self.subst.resolve(&joined);
                if let Ty::Concrete(ref h) = resolved
                    && !h.is_numeric()
                    && !matches!(h, HirType::Char | HirType::Str | HirType::Never)
                {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "ordering comparison requires numeric, `Char`, or `Str` operands, found `{h}`"
                        ),
                        span,
                    );
                }
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: hir_op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                        operand_ty: joined,
                    },
                    ty: Ty::bool(),
                    span,
                }
            }
        }
    }

    fn check_call(&mut self, callee: &ast::Expr, args: &[ast::CallArg], span: Span) -> TypedExpr {
        // Handle `std::io::println(...)`, `std::testing::assert_eq(...)`, etc.
        if let ast::ExprKind::Path(parts) = &callee.kind {
            if parts.len() >= 2 && parts[parts.len() - 2] == "io" {
                let method = parts.last().unwrap().as_str();
                return self.check_io_call(method, args, span);
            }
            if parts.len() >= 2 && parts[parts.len() - 2] == "testing" {
                let method = parts.last().unwrap().as_str();
                return self.check_testing_call(method, args, span);
            }
        }

        let ast::ExprKind::Ident(name) = &callee.kind else {
            self.diags.error(
                "E_INVALID_CALLEE",
                "indirect function calls are not yet supported in Sprint 2",
                callee.span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: self.subst.fresh_var(),
                span,
            };
        };

        // Built-in pure intrinsics: `hash`, `to_str`, `panic`, `bit_*`, `shl`, `shr`.
        match name.as_str() {
            "hash" => {
                self.reject_mut_args(args);
                self.check_arity("hash", args.len(), 1, span);
                if let Some(a) = args.first() {
                    let ta = self.check_expr(&a.expr, None);
                    return TypedExpr {
                        kind: TypedExprKind::Hash(Box::new(ta)),
                        ty: Ty::int(IntKind::U64),
                        span,
                    };
                }
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: Ty::int(IntKind::U64),
                    span,
                };
            }
            "to_str" => {
                self.reject_mut_args(args);
                self.check_arity("to_str", args.len(), 1, span);
                if let Some(a) = args.first() {
                    let ta = self.check_expr(&a.expr, None);
                    return TypedExpr {
                        kind: TypedExprKind::ToStr(Box::new(ta)),
                        ty: Ty::str(),
                        span,
                    };
                }
                return TypedExpr {
                    kind: TypedExprKind::StrLit(String::new()),
                    ty: Ty::str(),
                    span,
                };
            }
            "panic" => {
                self.reject_mut_args(args);
                if args.len() != 1 {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!("`panic` expects 1 argument (`Str`), found {}", args.len()),
                        span,
                    );
                }
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let ta = self.check_expr(&a.expr, Some(&Ty::str()));
                    self.coerce_or_error(&ta.ty, &Ty::str(), a.span);
                    targs.push(ta);
                }
                return TypedExpr {
                    kind: TypedExprKind::CallIntrinsic {
                        intrinsic: Intrinsic::Panic,
                        args: targs,
                    },
                    ty: Ty::never(),
                    span,
                };
            }
            "bit_and" | "bit_or" | "bit_xor" | "shl" | "shr" => {
                self.reject_mut_args(args);
                let intr = match name.as_str() {
                    "bit_and" => Intrinsic::BitAnd,
                    "bit_or" => Intrinsic::BitOr,
                    "bit_xor" => Intrinsic::BitXor,
                    "shl" => Intrinsic::Shl,
                    _ => Intrinsic::Shr,
                };
                if args.len() != 2 {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!("`{name}` expects 2 integer arguments, found {}", args.len()),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    };
                }
                let a = self.check_expr(&args[0].expr, None);
                let b = self.check_expr(&args[1].expr, Some(&a.ty));
                let ty = if matches!(intr, Intrinsic::Shl | Intrinsic::Shr) {
                    self.ensure_int(&a.ty, args[0].span);
                    self.ensure_int(&b.ty, args[1].span);
                    self.coerce_or_error(&b.ty, &a.ty, args[1].span);
                    a.ty.clone()
                } else {
                    let j = self.join_numeric(&a.ty, &b.ty, span);
                    self.ensure_int(&j, span);
                    j
                };
                return TypedExpr {
                    kind: TypedExprKind::CallIntrinsic {
                        intrinsic: intr,
                        args: vec![a, b],
                    },
                    ty,
                    span,
                };
            }
            "bit_not" => {
                self.reject_mut_args(args);
                if args.len() != 1 {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!("`bit_not` expects 1 integer argument, found {}", args.len()),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    };
                }
                let a = self.check_expr(&args[0].expr, None);
                self.ensure_int(&a.ty, args[0].span);
                let ty = a.ty.clone();
                return TypedExpr {
                    kind: TypedExprKind::CallIntrinsic {
                        intrinsic: Intrinsic::BitNot,
                        args: vec![a],
                    },
                    ty,
                    span,
                };
            }
            _ => {}
        }

        // User-defined function call (with explicit call-site `mut` enforcement per LANGUAGE.md §3.6).
        let Some(&callee_id) = self.fn_by_name.get(name) else {
            self.diags.error(
                "E_UNKNOWN_FN",
                format!("undefined function `{name}`"),
                callee.span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: self.subst.fresh_var(),
                span,
            };
        };

        let callee_is_effectful = self.fn_sigs[callee_id.0 as usize].is_effectful;
        let callee_params: Vec<(bool, Ty)> = self.fn_sigs[callee_id.0 as usize]
            .params
            .iter()
            .map(|(_, _, is_mut, t)| (*is_mut, t.clone()))
            .collect();
        let callee_ret = self.fn_sigs[callee_id.0 as usize].ret_ty.clone();
        let caller_is_effectful = self.fn_sigs[self.cur_fn_idx].is_effectful;

        if callee_is_effectful && !caller_is_effectful {
            self.diags.error(
                "E_EFFECT_IN_PURE_FN",
                format!(
                    "cannot call `effect fn` `{name}` from pure function `{}`; mark the caller `effect fn`",
                    self.fn_sigs[self.cur_fn_idx].name
                ),
                span,
            );
        }
        self.call_graph[self.cur_fn_idx].push((callee_id, span));

        if args.len() != callee_params.len() {
            self.diags.error(
                "E_ARITY_MISMATCH",
                format!(
                    "function `{name}` expects {} argument(s), found {}",
                    callee_params.len(),
                    args.len()
                ),
                span,
            );
        }

        let mut typed_args = Vec::new();
        for (idx, arg_ast) in args.iter().enumerate() {
            let param_spec = callee_params.get(idx).cloned();
            let (param_is_mut, expected_ty) = match param_spec {
                Some((m, t)) => (m, Some(t)),
                None => (false, None),
            };

            let mut mut_local = None;
            if param_is_mut {
                if !arg_ast.is_mut {
                    self.diags.error(
                        "E_MISSING_MUT_ARG",
                        format!(
                            "parameter {} of `{name}` is `mut`; pass it explicitly as `mut ...` at the call site",
                            idx + 1
                        ),
                        arg_ast.span,
                    );
                }
                if let ast::ExprKind::Ident(var_name) = &arg_ast.expr.kind {
                    if let Some(b) = self.lookup_local(var_name) {
                        if !b.is_mut {
                            self.diags.error(
                                "E_MUT_REQUIRED",
                                format!(
                                    "cannot pass immutable binding `{var_name}` to `mut` parameter of `{name}`; declare it with `let mut {var_name}`"
                                ),
                                arg_ast.span,
                            );
                        }
                        mut_local = Some(b.id);
                    }
                } else {
                    self.diags.error(
                        "E_MUT_REQUIRED",
                        format!("`mut` argument to `{name}` must be a mutable variable binding"),
                        arg_ast.span,
                    );
                }
            } else if arg_ast.is_mut {
                self.diags.error(
                    "E_UNEXPECTED_MUT_ARG",
                    format!("parameter {} of `{name}` is not `mut`; remove `mut` at call site", idx + 1),
                    arg_ast.span,
                );
            }

            let ta = self.check_expr(&arg_ast.expr, expected_ty.as_ref());
            if let Some(exp) = expected_ty {
                if param_is_mut {
                    // In-out `mut` parameters require exact type match (no lossy/one-way widening).
                    if self.subst.unify_exact(&ta.ty, &exp).is_err() {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "`mut` argument type mismatch: expected `{}`, found `{}`",
                                self.subst.format_ty(&exp),
                                self.subst.format_ty(&ta.ty)
                            ),
                            arg_ast.span,
                        );
                    }
                } else {
                    self.coerce_or_error(&ta.ty, &exp, arg_ast.span);
                }
                typed_args.push(TypedCallArg {
                    expr: ta,
                    param_ty: exp,
                    mut_local,
                });
            }
        }

        TypedExpr {
            kind: TypedExprKind::Call {
                callee: callee_id,
                callee_name: name.clone(),
                args: typed_args,
            },
            ty: callee_ret,
            span,
        }
    }

    fn check_method_call(
        &mut self,
        receiver: &ast::Expr,
        method: &bf_diagnostics::Spanned<String>,
        type_args: &[ast::TypeExpr],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        // Associated type calls like `Vec.new[Int]()`, `Bytes.from(s)`, `Str.from_utf8(b)`, `RawVal.alloc(1)`.
        if let ast::ExprKind::TypeRef { path, .. } = &receiver.kind {
            return self.check_assoc_call(path, method, type_args, args, span);
        }

        // Module-qualified call like `io.println(...)` or `testing.assert_eq(...)`.
        if let ast::ExprKind::Ident(mod_name) = &receiver.kind
            && self.lookup_local(mod_name).is_none()
            && let Some(path) = self.imported_modules.get(mod_name).cloned()
        {
            if path == ["std", "io"] {
                return self.check_io_call(&method.node, args, span);
            }
            if path == ["std", "testing"] {
                return self.check_testing_call(&method.node, args, span);
            }
        }

        let recv = self.check_expr(receiver, None);

        // Built-in explicit downcasts: `x.trunc_to_<prim>()` and `x.try_to_<int>()`.
        if let Some(suffix) = method.node.strip_prefix("trunc_to_") {
            self.reject_mut_args(args);
            if !args.is_empty() {
                self.diags.error(
                    "E_ARITY_MISMATCH",
                    format!("`{}` takes 0 arguments, found {}", method.node, args.len()),
                    span,
                );
            }
            let Some(target) = parse_numeric_suffix(suffix) else {
                self.diags.error(
                    "E_UNKNOWN_METHOD",
                    format!("unknown truncating cast method `{}`", method.node),
                    method.span,
                );
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                };
            };
            self.ensure_numeric(&recv.ty, receiver.span);
            return TypedExpr {
                kind: TypedExprKind::TruncCast {
                    to: target.clone(),
                    expr: Box::new(recv),
                },
                ty: Ty::Concrete(target),
                span,
            };
        }

        if let Some(suffix) = method.node.strip_prefix("try_to_") {
            self.reject_mut_args(args);
            if !args.is_empty() {
                self.diags.error(
                    "E_ARITY_MISMATCH",
                    format!("`{}` takes 0 arguments, found {}", method.node, args.len()),
                    span,
                );
            }
            let Some(target @ HirType::Int(_)) = parse_numeric_suffix(suffix) else {
                self.diags.error(
                    "E_UNKNOWN_METHOD",
                    format!(
                        "unknown checked cast method `{}` (expected integer target like `try_to_i32` or `try_to_u8`)",
                        method.node
                    ),
                    method.span,
                );
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                };
            };
            self.ensure_numeric(&recv.ty, receiver.span);
            return TypedExpr {
                kind: TypedExprKind::TryCast {
                    to: target.clone(),
                    expr: Box::new(recv),
                },
                ty: Ty::CheckedOverflow(Box::new(Ty::Concrete(target))),
                span,
            };
        }

        let recv_ty_for_err = recv.ty.clone();
        if let Some(res) = self.check_builtin_method(receiver, recv, method, type_args, args, span)
        {
            return res;
        }

        self.diags.error(
            "E_UNKNOWN_METHOD",
            format!(
                "no method `{}` found on type `{}`",
                method.node,
                self.subst.format_ty(&recv_ty_for_err)
            ),
            method.span,
        );
        TypedExpr {
            kind: TypedExprKind::UnitLit,
            ty: self.subst.fresh_var(),
            span,
        }
    }

    fn check_io_call(&mut self, method: &str, args: &[ast::CallArg], span: Span) -> TypedExpr {
        self.reject_mut_args(args);
        if !self.fn_sigs[self.cur_fn_idx].is_effectful {
            self.diags.error(
                "E_EFFECT_IN_PURE_FN",
                format!(
                    "calling `io.{method}` requires effect `io`, which is not allowed in pure function `{}`; mark signature `effect fn`",
                    self.fn_sigs[self.cur_fn_idx].name
                ),
                span,
            );
        }
        self.direct_effects[self.cur_fn_idx].insert(EffectTag::Io);

        match method {
            "println" | "eprintln" => {
                let intr = if method == "println" {
                    Intrinsic::IoPrintln
                } else {
                    Intrinsic::IoEprintln
                };
                if args.len() != 1 {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!("`io.{method}` expects 1 argument, found {}", args.len()),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::unit(),
                        span,
                    };
                }
                let arg = self.check_expr(&args[0].expr, None);
                TypedExpr {
                    kind: TypedExprKind::CallIntrinsic {
                        intrinsic: intr,
                        args: vec![arg],
                    },
                    ty: Ty::unit(),
                    span,
                }
            }
            "exit" => {
                if args.len() != 1 {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!("`io.exit` expects 1 integer exit code (0..=99), found {}", args.len()),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::never(),
                        span,
                    };
                }
                let code = self.check_expr(&args[0].expr, Some(&Ty::int(IntKind::I64)));
                self.coerce_or_error(&code.ty, &Ty::int(IntKind::I64), args[0].span);
                TypedExpr {
                    kind: TypedExprKind::CallIntrinsic {
                        intrinsic: Intrinsic::IoExit,
                        args: vec![code],
                    },
                    ty: Ty::never(),
                    span,
                }
            }
            _ => {
                self.diags.error(
                    "E_UNKNOWN_METHOD",
                    format!("unknown `std::io` function `io.{method}`"),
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

    fn check_if_let(
        &mut self,
        pattern: &ast::Pattern,
        scrutinee: &ast::Expr,
        then_block: &ast::Block,
        else_branch: Option<&ast::Expr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let scrut_t = self.check_expr(scrutinee, None);
        let resolved_scrut = self.subst.resolve(&scrut_t.ty);

        // General `#Tag` variant `if let #Tag(x) = expr { ... } else { ... }`
        if let Ty::Variant { arms: variant_arms, .. } = resolved_scrut {
            let mut then_arm: Option<TypedVariantArm> = None;
            if let ast::PatternKind::Tag { name, args } = &pattern.kind {
                if let Some(payload_opt) = variant_arms.get(name).cloned() {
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
                            _ => None,
                        },
                        _ => {
                            self.diags.error(
                                "E_PATTERN_ARITY",
                                format!("tag `#{name}` payload arity mismatch in `if let`"),
                                pattern.span,
                            );
                            None
                        }
                    };
                    let then_t = self.check_block(then_block, expected);
                    self.pop_scope();
                    let then_expr = TypedExpr {
                        ty: then_t.ty.clone(),
                        span: then_t.span,
                        kind: TypedExprKind::Block(then_t),
                    };
                    then_arm = Some(TypedVariantArm {
                        tag: name.clone(),
                        binding,
                        body: then_expr,
                    });
                } else {
                    self.diags.error(
                        "E_UNKNOWN_TAG",
                        format!("variant tag `#{name}` not found on `{}`", self.subst.format_ty(&scrut_t.ty)),
                        pattern.span,
                    );
                }
            } else {
                self.diags.error(
                    "E_UNSUPPORTED_PATTERN",
                    "expected `#Tag(...)` pattern in `if let`",
                    pattern.span,
                );
            }
            let Some(arm) = then_arm else {
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: Ty::unit(),
                    span,
                };
            };
            let (else_t, joined) = if let Some(el) = else_branch {
                let et = self.check_expr(el, expected);
                let j = self.join_types(&arm.body.ty, &et.ty, span);
                (et, j)
            } else {
                self.coerce_or_error(&arm.body.ty, &Ty::unit(), then_block.span);
                (
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::unit(),
                        span,
                    },
                    Ty::unit(),
                )
            };
            return TypedExpr {
                kind: TypedExprKind::MatchVariant {
                    scrutinee: Box::new(scrut_t),
                    arms: vec![arm],
                    default_arm: Some((None, Box::new(else_t))),
                },
                ty: joined,
                span,
            };
        }

        let inner_ty = match resolved_scrut {
            Ty::CheckedOverflow(inner) => *inner,
            other => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "`if let` requires a variant type, found `{}`",
                        self.subst.format_ty(&other)
                    ),
                    scrutinee.span,
                );
                self.subst.fresh_var()
            }
        };

        let mut ok_binding = None;
        let is_ok_pat = match &pattern.kind {
            ast::PatternKind::Tag { name, args } if name == "Ok" && args.len() == 1 => {
                self.push_scope();
                match &args[0].kind {
                    ast::PatternKind::Binding { is_mut, name: bname } => {
                        let id = self.alloc_local(bname.clone(), *is_mut, inner_ty.clone(), args[0].span);
                        ok_binding = Some((id, bname.clone(), inner_ty.clone()));
                    }
                    ast::PatternKind::Wildcard => {}
                    _ => {
                        self.diags.error(
                            "E_UNSUPPORTED_PATTERN",
                            "expected binding or `_` inside `#Ok(...)`",
                            args[0].span,
                        );
                    }
                }
                true
            }
            ast::PatternKind::Tag { name, args } if name == "Overflow" && args.is_empty() => {
                self.push_scope();
                false
            }
            _ => {
                self.diags.error(
                    "E_UNSUPPORTED_PATTERN",
                    "expected `#Ok(x)` or `#Overflow` pattern in `if let`",
                    pattern.span,
                );
                self.push_scope();
                true
            }
        };

        let then_t = self.check_block(then_block, expected);
        self.pop_scope();

        let (else_t, joined) = if let Some(el) = else_branch {
            let et = self.check_expr(el, expected);
            let j = self.join_types(&then_t.ty, &et.ty, span);
            (et, j)
        } else {
            self.coerce_or_error(&then_t.ty, &Ty::unit(), then_block.span);
            let unit_expr = TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: Ty::unit(),
                span,
            };
            (unit_expr, Ty::unit())
        };

        let then_expr = TypedExpr {
            ty: then_t.ty.clone(),
            span: then_t.span,
            kind: TypedExprKind::Block(then_t),
        };

        if is_ok_pat {
            TypedExpr {
                kind: TypedExprKind::MatchChecked {
                    scrutinee: Box::new(scrut_t),
                    ok_binding,
                    ok_body: Box::new(then_expr),
                    overflow_body: Box::new(else_t),
                },
                ty: joined,
                span,
            }
        } else {
            TypedExpr {
                kind: TypedExprKind::MatchChecked {
                    scrutinee: Box::new(scrut_t),
                    ok_binding: None,
                    ok_body: Box::new(else_t),
                    overflow_body: Box::new(then_expr),
                },
                ty: joined,
                span,
            }
        }
    }

    fn check_match(
        &mut self,
        scrutinee: &ast::Expr,
        arms: &[ast::MatchArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let scrut_t = self.check_expr(scrutinee, None);
        let resolved_scrut = self.subst.resolve(&scrut_t.ty);
        if let Ty::Variant { arms: v_arms, .. } = resolved_scrut {
            return self.check_variant_match(scrut_t, v_arms, arms, expected, span);
        }
        if let Ty::Nullable(inner) = resolved_scrut {
            return self.check_nullable_match(scrut_t, *inner, arms, expected, span);
        }
        if let Ty::Concrete(HirType::Nullable(inner)) = resolved_scrut {
            return self.check_nullable_match(scrut_t, Ty::Concrete(*inner), arms, expected, span);
        }
        if let Ty::CheckedOverflow(inner_ty) = resolved_scrut {
            let mut ok_arm: Option<(Option<(LocalId, String, Ty)>, TypedExpr)> = None;
            let mut overflow_arm: Option<TypedExpr> = None;

            for arm in arms {
                match &arm.pattern.kind {
                    ast::PatternKind::Tag { name, args } if name == "Ok" && args.len() == 1 => {
                        self.push_scope();
                        let binding = match &args[0].kind {
                            ast::PatternKind::Binding { is_mut, name: bname } => {
                                let id = self.alloc_local(
                                    bname.clone(),
                                    *is_mut,
                                    (*inner_ty).clone(),
                                    args[0].span,
                                );
                                Some((id, bname.clone(), (*inner_ty).clone()))
                            }
                            ast::PatternKind::Wildcard => None,
                            _ => {
                                self.diags.error(
                                    "E_UNSUPPORTED_PATTERN",
                                    "expected binding or `_` inside `#Ok(...)`",
                                    args[0].span,
                                );
                                None
                            }
                        };
                        let body = self.check_expr(&arm.body, expected);
                        self.pop_scope();
                        ok_arm = Some((binding, body));
                    }
                    ast::PatternKind::Tag { name, args }
                        if name == "Overflow" && args.is_empty() =>
                    {
                        let body = self.check_expr(&arm.body, expected);
                        overflow_arm = Some(body);
                    }
                    ast::PatternKind::Wildcard => {
                        let body = self.check_expr(&arm.body, expected);
                        if ok_arm.is_none() {
                            ok_arm = Some((None, body.clone()));
                        }
                        if overflow_arm.is_none() {
                            overflow_arm = Some(body);
                        }
                    }
                    _ => {
                        self.diags.error(
                            "E_UNSUPPORTED_PATTERN",
                            "expected `#Ok(...)`, `#Overflow`, or `_` when matching checked downcast result",
                            arm.pattern.span,
                        );
                    }
                }
            }

            if ok_arm.is_none() || overflow_arm.is_none() {
                self.diags.error(
                    "E_NON_EXHAUSTIVE_MATCH",
                    "non-exhaustive `match` on `[#Ok(T) | #Overflow]`: both `#Ok` and `#Overflow` must be handled",
                    span,
                );
            }
            let (ok_binding, ok_body) = ok_arm.unwrap_or_else(|| {
                (
                    None,
                    TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::unit(),
                        span,
                    },
                )
            });
            let overflow_body = overflow_arm.unwrap_or_else(|| TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: Ty::unit(),
                span,
            });
            let joined = self.join_types(&ok_body.ty, &overflow_body.ty, span);
            return TypedExpr {
                kind: TypedExprKind::MatchChecked {
                    scrutinee: Box::new(scrut_t),
                    ok_binding,
                    ok_body: Box::new(ok_body),
                    overflow_body: Box::new(overflow_body),
                },
                ty: joined,
                span,
            };
        }

        // Scalar match (Int, Bool, Char).
        let mut scalar_arms = Vec::new();
        let mut default_arm = None;
        let mut arm_ty: Option<Ty> = None;
        let mut seen_true = false;
        let mut seen_false = false;

        for arm in arms {
            match &arm.pattern.kind {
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
                    let id =
                        self.alloc_local(name.clone(), *is_mut, scrut_t.ty.clone(), arm.pattern.span);
                    let body = self.check_expr(&arm.body, expected);
                    self.pop_scope();
                    arm_ty = Some(match arm_ty {
                        Some(prev) => self.join_types(&prev, &body.ty, arm.span),
                        None => body.ty.clone(),
                    });
                    default_arm = Some((Some((id, name.clone())), Box::new(body)));
                }
                ast::PatternKind::IntLit { neg, val } => {
                    let lit = TypedExpr {
                        kind: TypedExprKind::IntLit {
                            neg: *neg,
                            raw: *val,
                        },
                        ty: scrut_t.ty.clone(),
                        span: arm.pattern.span,
                    };
                    self.ensure_int(&scrut_t.ty, arm.pattern.span);
                    let body = self.check_expr(&arm.body, expected);
                    arm_ty = Some(match arm_ty {
                        Some(prev) => self.join_types(&prev, &body.ty, arm.span),
                        None => body.ty.clone(),
                    });
                    scalar_arms.push((lit, body));
                }
                ast::PatternKind::BoolLit(b) => {
                    if *b {
                        seen_true = true;
                    } else {
                        seen_false = true;
                    }
                    self.coerce_or_error(&scrut_t.ty, &Ty::bool(), arm.pattern.span);
                    let lit = TypedExpr {
                        kind: TypedExprKind::BoolLit(*b),
                        ty: Ty::bool(),
                        span: arm.pattern.span,
                    };
                    let body = self.check_expr(&arm.body, expected);
                    arm_ty = Some(match arm_ty {
                        Some(prev) => self.join_types(&prev, &body.ty, arm.span),
                        None => body.ty.clone(),
                    });
                    scalar_arms.push((lit, body));
                }
                ast::PatternKind::CharLit(c) => {
                    self.coerce_or_error(&scrut_t.ty, &Ty::char(), arm.pattern.span);
                    let lit = TypedExpr {
                        kind: TypedExprKind::CharLit(*c),
                        ty: Ty::char(),
                        span: arm.pattern.span,
                    };
                    let body = self.check_expr(&arm.body, expected);
                    arm_ty = Some(match arm_ty {
                        Some(prev) => self.join_types(&prev, &body.ty, arm.span),
                        None => body.ty.clone(),
                    });
                    scalar_arms.push((lit, body));
                }
                ast::PatternKind::StrLit(s) => {
                    self.coerce_or_error(&scrut_t.ty, &Ty::str(), arm.pattern.span);
                    let lit = TypedExpr {
                        kind: TypedExprKind::StrLit(s.clone()),
                        ty: Ty::str(),
                        span: arm.pattern.span,
                    };
                    let body = self.check_expr(&arm.body, expected);
                    arm_ty = Some(match arm_ty {
                        Some(prev) => self.join_types(&prev, &body.ty, arm.span),
                        None => body.ty.clone(),
                    });
                    scalar_arms.push((lit, body));
                }
                _ => {
                    self.diags.error(
                        "E_UNSUPPORTED_PATTERN",
                        "unsupported pattern in Sprint 1 `match`",
                        arm.pattern.span,
                    );
                }
            }
        }

        let is_bool_exhaustive =
            matches!(self.subst.resolve(&scrut_t.ty), Ty::Concrete(HirType::Bool))
                && seen_true
                && seen_false;
        if default_arm.is_none() && !is_bool_exhaustive {
            self.diags.error(
                "E_NON_EXHAUSTIVE_MATCH",
                "non-exhaustive `match`: add a wildcard `_ => ...` arm",
                span,
            );
        }

        TypedExpr {
            kind: TypedExprKind::MatchScalar {
                scrutinee: Box::new(scrut_t),
                arms: scalar_arms,
                default_arm,
            },
            ty: arm_ty.unwrap_or_else(Ty::unit),
            span,
        }
    }

    fn is_never(&self, ty: &Ty) -> bool {
        matches!(self.subst.resolve(ty), Ty::Concrete(HirType::Never))
    }

    fn ensure_numeric(&mut self, ty: &Ty, span: Span) {
        if let Ty::Concrete(h) = self.subst.resolve(ty)
            && !h.is_numeric()
            && h != HirType::Never
        {
            self.diags.error(
                "E_TYPE_MISMATCH",
                format!("expected numeric type, found `{h}`"),
                span,
            );
        }
    }

    fn ensure_int(&mut self, ty: &Ty, span: Span) {
        match self.subst.resolve(ty) {
            Ty::Concrete(HirType::Int(_) | HirType::Never) | Ty::IntLit(_) | Ty::Var(_) => {}
            other => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!("expected integer type, found `{}`", self.subst.format_ty(&other)),
                    span,
                );
            }
        }
    }

    /// Site-local coercion check: accepts `Never -> T`, `T -> T?`, variant subtyping,
    /// exact unification, or lossless numeric widening `from -> to` per LANGUAGE.md §3.1–§3.2.
    fn coerce_or_error(&mut self, from: &Ty, to: &Ty, span: Span) {
        let f = self.subst.resolve(from);
        let t = self.subst.resolve(to);
        if matches!(f, Ty::Concrete(HirType::Never)) {
            return;
        }
        // Site-local `T -> T?` coercion (`LANGUAGE.md §3.2`).
        if let Ty::Nullable(to_inner) = &t {
            if !matches!(f, Ty::Nullable(_) | Ty::Concrete(HirType::Nullable(_))) {
                self.coerce_or_error(&f, to_inner, span);
                return;
            }
        }
        if let Ty::Concrete(HirType::Nullable(to_inner)) = &t {
            if !matches!(f, Ty::Nullable(_) | Ty::Concrete(HirType::Nullable(_))) {
                self.coerce_or_error(&f, &Ty::Concrete((**to_inner).clone()), span);
                return;
            }
        }
        // Variant subtyping / row absorption (`from` arms subset of `to` arms, or open `to`).
        if let (
            Ty::Variant { arms: fa, .. },
            Ty::Variant {
                arms: ta,
                open_var: to_open,
            },
        ) = (&f, &t)
        {
            let mut ok = true;
            for (tag, fp) in fa {
                if let Some(tp) = ta.get(tag) {
                    match (fp, tp) {
                        (None, None) => {}
                        (Some(a), Some(b)) => self.coerce_or_error(a, b, span),
                        _ => ok = false,
                    }
                } else if let Some(oid) = to_open {
                    if self.subst.add_open_variant_arm(*oid, tag.clone(), fp.clone()).is_err() {
                        ok = false;
                    }
                } else {
                    ok = false;
                }
            }
            if !ok {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "type mismatch: expected `{}`, found `{}`",
                        self.subst.format_ty(&t),
                        self.subst.format_ty(&f)
                    ),
                    span,
                );
            }
            return;
        }
        if let (Ty::CheckedOverflow(fi), Ty::Variant { arms: ta, open_var }) = (&f, &t) {
            let mut fa = BTreeMap::new();
            fa.insert("Ok".to_string(), Some((**fi).clone()));
            fa.insert("Overflow".to_string(), None);
            let f_var = Ty::Variant { arms: fa, open_var: None };
            let t_var = Ty::Variant {
                arms: ta.clone(),
                open_var: *open_var,
            };
            self.coerce_or_error(&f_var, &t_var, span);
            return;
        }
        if let (Ty::Concrete(hf), Ty::Concrete(ht)) = (&f, &t) {
            if can_widen(hf, ht) {
                return;
            }
            self.diags.error(
                "E_TYPE_MISMATCH",
                format!("type mismatch: expected `{ht}`, found `{hf}` (no lossless widening)"),
                span,
            );
            return;
        }
        if self.subst.unify_exact(&f, &t).is_err() {
            self.diags.error(
                "E_TYPE_MISMATCH",
                format!(
                    "type mismatch: expected `{}`, found `{}`",
                    self.subst.format_ty(&t),
                    self.subst.format_ty(&f)
                ),
                span,
            );
        }
    }

    fn join_types(&mut self, a: &Ty, b: &Ty, span: Span) -> Ty {
        let ra = self.subst.resolve(a);
        let rb = self.subst.resolve(b);
        if matches!(ra, Ty::Concrete(HirType::Never)) {
            return rb;
        }
        if matches!(rb, Ty::Concrete(HirType::Never)) {
            return ra;
        }
        // Nullable join: `join(T, U?) = join(T, U)?` and `join(T?, U?) = join(T, U)?`.
        match (&ra, &rb) {
            (Ty::Nullable(ia), Ty::Nullable(ib)) => {
                let j = self.join_types(ia, ib, span);
                return Ty::nullable(j);
            }
            (Ty::Nullable(ia), other) | (other, Ty::Nullable(ia)) => {
                let j = self.join_types(ia, other, span);
                return Ty::nullable(j);
            }
            _ => {}
        }
        // Structural variant join: union tag sets, unifying payloads of shared tags!
        if let (
            Ty::Variant {
                arms: aa,
                open_var: oa,
            },
            Ty::Variant {
                arms: ab,
                open_var: ob,
            },
        ) = (&ra, &rb)
        {
            let mut merged = aa.clone();
            for (tag, pb) in ab {
                if let Some(pa) = merged.get(tag).cloned() {
                    match (pa, pb) {
                        (None, None) => {}
                        (Some(ta), Some(tb)) => {
                            let j = self.join_types(&ta, tb, span);
                            merged.insert(tag.clone(), Some(j));
                        }
                        _ => {
                            self.diags.error(
                                "E_TYPE_MISMATCH",
                                format!("conflicting payload arity for variant tag `#{tag}`"),
                                span,
                            );
                        }
                    }
                } else {
                    merged.insert(tag.clone(), pb.clone());
                }
            }
            if let Some(id) = oa {
                self.subst.open_variant_arms.insert(*id, merged.clone());
            }
            if let Some(id) = ob {
                self.subst.open_variant_arms.insert(*id, merged.clone());
            }
            return Ty::Variant {
                arms: merged,
                open_var: oa.or(*ob),
            };
        }
        if let (Ty::Concrete(ha), Ty::Concrete(hb)) = (&ra, &rb) {
            if ha == hb {
                return Ty::Concrete(ha.clone());
            }
            if ha.is_numeric() && hb.is_numeric() {
                if let Some(j) = numeric_join(ha, hb) {
                    return Ty::Concrete(j);
                }
                self.diags.error(
                    "E_NO_LOSSLESS_JOIN",
                    format!(
                        "cannot join numeric types `{ha}` and `{hb}` losslessly; add an explicit conversion"
                    ),
                    span,
                );
                return Ty::Concrete(ha.clone());
            }
            self.diags.error(
                "E_TYPE_MISMATCH",
                format!("incompatible types `{ha}` and `{hb}`"),
                span,
            );
            return Ty::Concrete(ha.clone());
        }
        if let Ok(u) = self.subst.unify_exact(&ra, &rb) {
            u
        } else {
            self.diags.error(
                "E_TYPE_MISMATCH",
                format!(
                    "incompatible types `{}` and `{}`",
                    self.subst.format_ty(&ra),
                    self.subst.format_ty(&rb)
                ),
                span,
            );
            ra
        }
    }

    fn join_numeric(&mut self, a: &Ty, b: &Ty, span: Span) -> Ty {
        let joined = self.join_types(a, b, span);
        self.ensure_numeric(&joined, span);
        joined
    }

    fn finalize_or_error(&mut self, ty: &Ty, span: Span) -> HirType {
        match self.subst.finalize(ty) {
            Ok(h) => h,
            Err(msg) => {
                self.diags.error("E_AMBIGUOUS_TYPE", msg, span);
                HirType::Unit
            }
        }
    }

    fn wrap_widen(&self, expr: HirExpr, target: &HirType) -> HirExpr {
        if expr.ty == *target || expr.ty == HirType::Never {
            return expr;
        }
        let span = expr.span;
        // `T -> T?` coercion (`MakeSome`, widening inner numeric if needed).
        if let HirType::Nullable(inner) = target {
            if !matches!(expr.ty, HirType::Nullable(_)) {
                let inner_expr = self.wrap_widen(expr, inner);
                return HirExpr {
                    kind: HirExprKind::MakeSome(Box::new(inner_expr)),
                    ty: target.clone(),
                    span,
                };
            }
        }
        // Variant row widening (`[#Ok(T)]` or `CheckedOverflow(T)` -> `[#Ok(T) | #Fail(Str)]`).
        if let HirType::Variant(_) = target {
            if matches!(expr.ty, HirType::Variant(_) | HirType::CheckedOverflow(_)) {
                return HirExpr {
                    kind: HirExprKind::WidenVariant {
                        expr: Box::new(expr),
                    },
                    ty: target.clone(),
                    span,
                };
            }
        }
        if can_widen(&expr.ty, target) {
            let from = expr.ty.clone();
            HirExpr {
                kind: HirExprKind::Widen {
                    from,
                    to: target.clone(),
                    expr: Box::new(expr),
                },
                ty: target.clone(),
                span,
            }
        } else {
            expr
        }
    }

    fn materialize_block(&mut self, block: TypedBlock, expected: Option<&HirType>) -> HirBlock {
        let mut stmts = Vec::with_capacity(block.stmts.len());
        for s in block.stmts {
            stmts.push(self.materialize_stmt(s));
        }
        let concrete_ty = self.finalize_or_error(&block.ty, block.span);
        let tail = block.tail.map(|t| {
            let mut ht = self.materialize_expr(*t);
            if let Some(exp) = expected {
                ht = self.wrap_widen(ht, exp);
            }
            Box::new(ht)
        });
        let final_ty = if let Some(exp) = expected {
            if concrete_ty != HirType::Never && can_widen(&concrete_ty, exp) {
                exp.clone()
            } else {
                concrete_ty
            }
        } else {
            concrete_ty
        };
        HirBlock {
            stmts,
            tail,
            ty: final_ty,
            span: block.span,
        }
    }

    fn materialize_stmt(&mut self, stmt: TypedStmt) -> HirStmt {
        match stmt {
            TypedStmt::Let {
                id,
                name,
                is_mut,
                ty,
                value,
                span,
            } => {
                let concrete = self.finalize_or_error(&ty, span);
                let val = self.materialize_expr(value);
                let val = self.wrap_widen(val, &concrete);
                HirStmt::Let {
                    id,
                    name,
                    is_mut,
                    ty: concrete,
                    value: val,
                    span,
                }
            }
            TypedStmt::Assign {
                id,
                name,
                target_ty,
                value,
                span,
            } => {
                let concrete = self.finalize_or_error(&target_ty, span);
                let val = self.materialize_expr(value);
                let val = self.wrap_widen(val, &concrete);
                HirStmt::Assign {
                    id,
                    name,
                    value: val,
                    span,
                }
            }
            TypedStmt::IndexAssign {
                target_id,
                target_name,
                target_ty,
                index,
                index_expected,
                value,
                value_expected,
                span,
            } => {
                let c_target = self.finalize_or_error(&target_ty, span);
                let c_idx_exp = self.finalize_or_error(&index_expected, index.span);
                let c_val_exp = self.finalize_or_error(&value_expected, value.span);
                let h_idx = self.materialize_expr(index);
                let h_idx = self.wrap_widen(h_idx, &c_idx_exp);
                let h_val = self.materialize_expr(value);
                let h_val = self.wrap_widen(h_val, &c_val_exp);
                HirStmt::IndexAssign {
                    target_id,
                    target_name,
                    target_ty: c_target,
                    index: h_idx,
                    value: h_val,
                    span,
                }
            }
            TypedStmt::While { cond, body, span } => {
                let c = self.materialize_expr(cond);
                let b = self.materialize_block(body, Some(&HirType::Unit));
                HirStmt::While {
                    cond: c,
                    body: b,
                    span,
                }
            }
            TypedStmt::ForRange {
                var_id,
                var_name,
                var_ty,
                start,
                end,
                inclusive,
                body,
                span,
            } => {
                let c_var = self.finalize_or_error(&var_ty, span);
                let hs = self.materialize_expr(start);
                let hs = self.wrap_widen(hs, &c_var);
                let he = self.materialize_expr(end);
                let he = self.wrap_widen(he, &c_var);
                let hb = self.materialize_block(body, Some(&HirType::Unit));
                HirStmt::ForRange {
                    var_id,
                    var_name,
                    var_ty: c_var,
                    start: hs,
                    end: he,
                    inclusive,
                    body: hb,
                    span,
                }
            }
            TypedStmt::ForCollection {
                var_id,
                var_name,
                var_ty,
                iter,
                body,
                span,
            } => {
                let c_var = self.finalize_or_error(&var_ty, span);
                let hi = self.materialize_expr(iter);
                let hb = self.materialize_block(body, Some(&HirType::Unit));
                HirStmt::ForCollection {
                    var_id,
                    var_name,
                    var_ty: c_var,
                    iter: hi,
                    body: hb,
                    span,
                }
            }
            TypedStmt::Expr(e) => HirStmt::Expr(self.materialize_expr(e)),
        }
    }

    fn materialize_expr(&mut self, expr: TypedExpr) -> HirExpr {
        let span = expr.span;
        let ty = self.finalize_or_error(&expr.ty, span);
        match expr.kind {
            TypedExprKind::IntLit { neg, raw } => {
                let kind = self.validate_int_literal(neg, raw, &ty, span);
                HirExpr { kind, ty, span }
            }
            TypedExprKind::FloatLit(v) => HirExpr {
                kind: HirExprKind::FloatLit(v),
                ty,
                span,
            },
            TypedExprKind::BoolLit(b) => HirExpr {
                kind: HirExprKind::BoolLit(b),
                ty,
                span,
            },
            TypedExprKind::CharLit(c) => HirExpr {
                kind: HirExprKind::CharLit(c),
                ty,
                span,
            },
            TypedExprKind::StrLit(s) => HirExpr {
                kind: HirExprKind::StrLit(s),
                ty,
                span,
            },
            TypedExprKind::BytesLit(b) => HirExpr {
                kind: HirExprKind::BytesLit(b),
                ty,
                span,
            },
            TypedExprKind::NullLit => HirExpr {
                kind: HirExprKind::NullLit,
                ty,
                span,
            },
            TypedExprKind::UnitLit => HirExpr {
                kind: HirExprKind::UnitLit,
                ty,
                span,
            },
            TypedExprKind::Local(id, name) => HirExpr {
                kind: HirExprKind::Local(id, name),
                ty,
                span,
            },
            TypedExprKind::Coalesce {
                lhs,
                rhs,
                target_ty,
            } => {
                let c_target = self.finalize_or_error(&target_ty, span);
                let hl = self.materialize_expr(*lhs);
                let hr = self.materialize_expr(*rhs);
                let hr = self.wrap_widen(hr, &c_target);
                HirExpr {
                    kind: HirExprKind::Coalesce {
                        lhs: Box::new(hl),
                        rhs: Box::new(hr),
                    },
                    ty: c_target,
                    span,
                }
            }
            TypedExprKind::MakeRange {
                kind,
                start,
                end,
                elem_ty,
            } => {
                let c_elem = elem_ty.map(|e| self.finalize_or_error(&e, span));
                let hs = start.map(|s| {
                    let ms = self.materialize_expr(*s);
                    let ms = if let Some(ref et) = c_elem {
                        self.wrap_widen(ms, et)
                    } else {
                        ms
                    };
                    Box::new(ms)
                });
                let he = end.map(|e| {
                    let me = self.materialize_expr(*e);
                    let me = if let Some(ref et) = c_elem {
                        self.wrap_widen(me, et)
                    } else {
                        me
                    };
                    Box::new(me)
                });
                HirExpr {
                    kind: HirExprKind::MakeRange {
                        kind,
                        start: hs,
                        end: he,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::MakeVariant { tag, payload } => {
                let hp = payload.map(|(e, pty)| {
                    let c_pty = self.finalize_or_error(&pty, e.span);
                    let me = self.materialize_expr(*e);
                    Box::new(self.wrap_widen(me, &c_pty))
                });
                HirExpr {
                    kind: HirExprKind::MakeVariant { tag, payload: hp },
                    ty,
                    span,
                }
            }
            TypedExprKind::StrConcat { lhs, rhs } => {
                let hl = self.materialize_expr(*lhs);
                let hr = self.materialize_expr(*rhs);
                HirExpr {
                    kind: HirExprKind::StrConcat {
                        lhs: Box::new(hl),
                        rhs: Box::new(hr),
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::ToStr(inner) => {
                let hi = self.materialize_expr(*inner);
                HirExpr {
                    kind: HirExprKind::ToStr(Box::new(hi)),
                    ty,
                    span,
                }
            }
            TypedExprKind::Hash(inner) => {
                let hi = self.materialize_expr(*inner);
                HirExpr {
                    kind: HirExprKind::Hash(Box::new(hi)),
                    ty,
                    span,
                }
            }
            TypedExprKind::Index {
                receiver,
                index,
                index_expected,
            } => {
                let hr = self.materialize_expr(*receiver);
                let c_idx = self.finalize_or_error(&index_expected, index.span);
                let hi = self.materialize_expr(*index);
                let hi = self.wrap_widen(hi, &c_idx);
                HirExpr {
                    kind: HirExprKind::Index {
                        receiver: Box::new(hr),
                        index: Box::new(hi),
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::FieldAccess { receiver, field } => {
                let hr = self.materialize_expr(*receiver);
                HirExpr {
                    kind: HirExprKind::FieldAccess {
                        receiver: Box::new(hr),
                        field,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::Try {
                scrutinee,
                ok_ty,
                target_ret_ty,
            } => {
                let hs = self.materialize_expr(*scrutinee);
                let c_ok = self.finalize_or_error(&ok_ty, span);
                let c_ret = self.finalize_or_error(&target_ret_ty, span);
                HirExpr {
                    kind: HirExprKind::Try {
                        scrutinee: Box::new(hs),
                        ok_ty: c_ok.clone(),
                        target_ret_ty: c_ret,
                    },
                    ty: c_ok,
                    span,
                }
            }
            TypedExprKind::CtorCall { op, args } => {
                let mut hargs = Vec::with_capacity(args.len());
                for (a, exp) in args {
                    let pt = self.finalize_or_error(&exp, a.span);
                    let ha = self.materialize_expr(a);
                    hargs.push(self.wrap_widen(ha, &pt));
                }
                HirExpr {
                    kind: HirExprKind::CtorCall { op, args: hargs },
                    ty,
                    span,
                }
            }
            TypedExprKind::MethodCall { receiver, op, args } => {
                let hr = self.materialize_expr(*receiver);
                let mut hargs = Vec::with_capacity(args.len());
                for (a, exp) in args {
                    let pt = self.finalize_or_error(&exp, a.span);
                    let ha = self.materialize_expr(a);
                    let ha = if op == ReadMethodOp::BytesSlice {
                        // Coerce integer endpoints inside a range argument to `usize` if needed.
                        if let HirExprKind::MakeRange {
                            kind,
                            start,
                            end,
                        } = ha.kind
                        {
                            let usize_ty = HirType::Int(IntKind::Usize);
                            HirExpr {
                                kind: HirExprKind::MakeRange {
                                    kind,
                                    start: start.map(|s| Box::new(self.wrap_widen(*s, &usize_ty))),
                                    end: end.map(|e| Box::new(self.wrap_widen(*e, &usize_ty))),
                                },
                                ty: pt.clone(),
                                span: ha.span,
                            }
                        } else {
                            ha
                        }
                    } else {
                        self.wrap_widen(ha, &pt)
                    };
                    hargs.push(ha);
                }
                HirExpr {
                    kind: HirExprKind::MethodCall {
                        receiver: Box::new(hr),
                        op,
                        args: hargs,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::MutMethodCall {
                target_id,
                target_name,
                target_ty,
                op,
                args,
            } => {
                let c_target = self.finalize_or_error(&target_ty, span);
                let mut hargs = Vec::with_capacity(args.len());
                for (a, exp) in args {
                    let pt = self.finalize_or_error(&exp, a.span);
                    let ha = self.materialize_expr(a);
                    hargs.push(self.wrap_widen(ha, &pt));
                }
                HirExpr {
                    kind: HirExprKind::MutMethodCall {
                        target_id,
                        target_name,
                        target_ty: c_target,
                        op,
                        args: hargs,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::TestingAssert { cond, msg } => {
                let hc = self.materialize_expr(*cond);
                let hm = msg.map(|m| Box::new(self.materialize_expr(*m)));
                HirExpr {
                    kind: HirExprKind::TestingAssert {
                        cond: Box::new(hc),
                        msg: hm,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::TestingAssertEq {
                actual,
                expected,
                operand_ty,
                negate,
            } => {
                let op_ty = self.finalize_or_error(&operand_ty, span);
                let ha = self.materialize_expr(*actual);
                let he = self.materialize_expr(*expected);
                let ha = self.wrap_widen(ha, &op_ty);
                let he = self.wrap_widen(he, &op_ty);
                HirExpr {
                    kind: HirExprKind::TestingAssertEq {
                        actual: Box::new(ha),
                        expected: Box::new(he),
                        negate,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::TestingFail { msg } => {
                let hm = self.materialize_expr(*msg);
                HirExpr {
                    kind: HirExprKind::TestingFail { msg: Box::new(hm) },
                    ty,
                    span,
                }
            }
            TypedExprKind::TestingRcStats { body } => {
                let hb = self.materialize_block(body, None);
                HirExpr {
                    kind: HirExprKind::TestingRcStats { body: hb },
                    ty,
                    span,
                }
            }
            TypedExprKind::TestingAssertNoLeaks { body } => {
                let hb = self.materialize_block(body, None);
                HirExpr {
                    kind: HirExprKind::TestingAssertNoLeaks { body: hb },
                    ty,
                    span,
                }
            }
            TypedExprKind::TestingExpectExit {
                expected_code,
                thunk_id,
            } => {
                let hc = self.materialize_expr(*expected_code);
                let hc = self.wrap_widen(hc, &HirType::Int(IntKind::I32));
                HirExpr {
                    kind: HirExprKind::TestingExpectExit {
                        expected_code: Box::new(hc),
                        thunk_id,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::Unary { op, expr: inner } => {
                let hi = self.materialize_expr(*inner);
                HirExpr {
                    kind: HirExprKind::Unary {
                        op,
                        expr: Box::new(hi),
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::Binary {
                op,
                lhs,
                rhs,
                operand_ty,
            } => {
                let op_ty = self.finalize_or_error(&operand_ty, span);
                let hl = self.materialize_expr(*lhs);
                let hr = self.materialize_expr(*rhs);
                let hl = self.wrap_widen(hl, &op_ty);
                let hr = self.wrap_widen(hr, &op_ty);
                HirExpr {
                    kind: HirExprKind::Binary {
                        op,
                        lhs: Box::new(hl),
                        rhs: Box::new(hr),
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::TruncCast { to, expr: inner } => {
                let hi = self.materialize_expr(*inner);
                let from = hi.ty.clone();
                HirExpr {
                    kind: HirExprKind::TruncCast {
                        from,
                        to,
                        expr: Box::new(hi),
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::TryCast { to, expr: inner } => {
                let hi = self.materialize_expr(*inner);
                let from = hi.ty.clone();
                HirExpr {
                    kind: HirExprKind::TryCast {
                        from,
                        to,
                        expr: Box::new(hi),
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::Call {
                callee,
                callee_name,
                args,
            } => {
                let mut hargs = Vec::with_capacity(args.len());
                for arg in args {
                    let pt = self.finalize_or_error(&arg.param_ty, arg.expr.span);
                    let ha = self.materialize_expr(arg.expr);
                    let ha = self.wrap_widen(ha, &pt);
                    hargs.push(HirCallArg {
                        expr: ha,
                        mut_local: arg.mut_local,
                    });
                }
                HirExpr {
                    kind: HirExprKind::Call {
                        callee,
                        callee_name,
                        args: hargs,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::CallIntrinsic { intrinsic, args } => {
                let mut hargs: Vec<HirExpr> = args
                    .into_iter()
                    .map(|a| self.materialize_expr(a))
                    .collect();
                match intrinsic {
                    Intrinsic::BitAnd | Intrinsic::BitOr | Intrinsic::BitXor => {
                        hargs = hargs
                            .into_iter()
                            .map(|a| self.wrap_widen(a, &ty))
                            .collect();
                    }
                    Intrinsic::Shl | Intrinsic::Shr => {
                        if hargs.len() == 2 {
                            let target = hargs[0].ty.clone();
                            let shift = self.wrap_widen(hargs.pop().unwrap(), &target);
                            hargs.push(shift);
                        }
                    }
                    Intrinsic::IoExit => {
                        if let Some(code) = hargs.pop() {
                            hargs.push(self.wrap_widen(code, &HirType::Int(IntKind::I64)));
                        }
                    }
                    _ => {}
                }
                HirExpr {
                    kind: HirExprKind::CallIntrinsic {
                        intrinsic,
                        args: hargs,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::Block(b) => {
                let hb = self.materialize_block(b, Some(&ty));
                HirExpr {
                    kind: HirExprKind::Block(hb),
                    ty,
                    span,
                }
            }
            TypedExprKind::If {
                cond,
                then_block,
                else_branch,
            } => {
                let hc = self.materialize_expr(*cond);
                let ht = self.materialize_block(then_block, Some(&ty));
                let he = else_branch.map(|e| {
                    let me = self.materialize_expr(*e);
                    Box::new(self.wrap_widen(me, &ty))
                });
                HirExpr {
                    kind: HirExprKind::If {
                        cond: Box::new(hc),
                        then_block: ht,
                        else_branch: he,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::MatchChecked {
                scrutinee,
                ok_binding,
                ok_body,
                overflow_body,
            } => {
                let hs = self.materialize_expr(*scrutinee);
                let hbind = ok_binding.map(|(id, name, bty)| {
                    let ct = self.finalize_or_error(&bty, span);
                    (id, name, ct)
                });
                let hok = self.materialize_expr(*ok_body);
                let hok = self.wrap_widen(hok, &ty);
                let hov = self.materialize_expr(*overflow_body);
                let hov = self.wrap_widen(hov, &ty);
                HirExpr {
                    kind: HirExprKind::MatchChecked {
                        scrutinee: Box::new(hs),
                        ok_binding: hbind,
                        ok_body: Box::new(hok),
                        overflow_body: Box::new(hov),
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::MatchVariant {
                scrutinee,
                arms,
                default_arm,
            } => {
                let hs = self.materialize_expr(*scrutinee);
                let mut harms = Vec::with_capacity(arms.len());
                for arm in arms {
                    let hbind = arm.binding.map(|(id, name, bty)| {
                        let ct = self.finalize_or_error(&bty, span);
                        (id, name, ct)
                    });
                    let hb = self.materialize_expr(arm.body);
                    let hb = self.wrap_widen(hb, &ty);
                    harms.push(HirVariantArm {
                        tag: arm.tag,
                        binding: hbind,
                        body: hb,
                    });
                }
                let hdef = default_arm.map(|(bind, body)| {
                    let hb = self.materialize_expr(*body);
                    (bind, Box::new(self.wrap_widen(hb, &ty)))
                });
                HirExpr {
                    kind: HirExprKind::MatchVariant {
                        scrutinee: Box::new(hs),
                        arms: harms,
                        default_arm: hdef,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::MatchNullable {
                scrutinee,
                null_body,
                some_binding,
                some_body,
            } => {
                let hs = self.materialize_expr(*scrutinee);
                let hnull = self.materialize_expr(*null_body);
                let hnull = self.wrap_widen(hnull, &ty);
                let hbind = some_binding.map(|(id, name, bty)| {
                    let ct = self.finalize_or_error(&bty, span);
                    (id, name, ct)
                });
                let hsome = self.materialize_expr(*some_body);
                let hsome = self.wrap_widen(hsome, &ty);
                HirExpr {
                    kind: HirExprKind::MatchNullable {
                        scrutinee: Box::new(hs),
                        null_body: Box::new(hnull),
                        some_binding: hbind,
                        some_body: Box::new(hsome),
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::MatchScalar {
                scrutinee,
                arms,
                default_arm,
            } => {
                let hs = self.materialize_expr(*scrutinee);
                let mut harms = Vec::with_capacity(arms.len());
                for (lit, body) in arms {
                    let hlit = self.materialize_expr(lit);
                    let hbody = self.materialize_expr(body);
                    let hbody = self.wrap_widen(hbody, &ty);
                    harms.push(HirScalarArm {
                        literal: hlit,
                        body: hbody,
                    });
                }
                let hdef = default_arm.map(|(bind, body)| {
                    let hb = self.materialize_expr(*body);
                    (bind, Box::new(self.wrap_widen(hb, &ty)))
                });
                HirExpr {
                    kind: HirExprKind::MatchScalar {
                        scrutinee: Box::new(hs),
                        arms: harms,
                        default_arm: hdef,
                    },
                    ty,
                    span,
                }
            }
            TypedExprKind::Loop { body } => {
                let hb = self.materialize_block(body, Some(&HirType::Unit));
                HirExpr {
                    kind: HirExprKind::Loop { body: hb },
                    ty,
                    span,
                }
            }
            TypedExprKind::Break { value, target_ty } => {
                let concrete_target = self.finalize_or_error(&target_ty, span);
                let hv = value.map(|v| {
                    let mv = self.materialize_expr(*v);
                    Box::new(self.wrap_widen(mv, &concrete_target))
                });
                HirExpr {
                    kind: HirExprKind::Break { value: hv },
                    ty,
                    span,
                }
            }
            TypedExprKind::Continue => HirExpr {
                kind: HirExprKind::Continue,
                ty,
                span,
            },
            TypedExprKind::Return { value, target_ty } => {
                let concrete_target = self.finalize_or_error(&target_ty, span);
                let hv = value.map(|v| {
                    let mv = self.materialize_expr(*v);
                    Box::new(self.wrap_widen(mv, &concrete_target))
                });
                HirExpr {
                    kind: HirExprKind::Return { value: hv },
                    ty,
                    span,
                }
            }
        }
    }

    fn validate_int_literal(
        &mut self,
        neg: bool,
        raw: u128,
        ty: &HirType,
        span: Span,
    ) -> HirExprKind {
        let HirType::Int(k) = ty else {
            return HirExprKind::IntLit(0);
        };
        if k.is_signed() {
            let max_neg_mag = k.min_signed().unsigned_abs();
            if neg {
                if raw > max_neg_mag {
                    self.diags.error(
                        "E_INT_LITERAL_RANGE",
                        format!("literal `-{raw}` is out of range for `{k}`"),
                        span,
                    );
                    return HirExprKind::IntLit(0);
                }
                let val = if raw == max_neg_mag {
                    k.min_signed()
                } else {
                    -(raw as i128)
                };
                HirExprKind::IntLit(val)
            } else {
                if raw > k.max_unsigned() {
                    self.diags.error(
                        "E_INT_LITERAL_RANGE",
                        format!("literal `{raw}` is out of range for `{k}`"),
                        span,
                    );
                    return HirExprKind::IntLit(0);
                }
                HirExprKind::IntLit(raw as i128)
            }
        } else {
            if neg {
                self.diags.error(
                    "E_UNSIGNED_NEG",
                    format!("cannot negate unsigned integer literal for `{k}`"),
                    span,
                );
                return HirExprKind::UintLit(0);
            }
            if raw > k.max_unsigned() {
                self.diags.error(
                    "E_INT_LITERAL_RANGE",
                    format!("literal `{raw}` is out of range for `{k}`"),
                    span,
                );
                return HirExprKind::UintLit(0);
            }
            HirExprKind::UintLit(raw)
        }
    }
}

fn parse_numeric_suffix(suffix: &str) -> Option<HirType> {
    match suffix {
        "i8" => Some(HirType::Int(IntKind::I8)),
        "i16" => Some(HirType::Int(IntKind::I16)),
        "i32" => Some(HirType::Int(IntKind::I32)),
        "i64" | "int" => Some(HirType::Int(IntKind::I64)),
        "i128" => Some(HirType::Int(IntKind::I128)),
        "isize" => Some(HirType::Int(IntKind::Isize)),
        "u8" => Some(HirType::Int(IntKind::U8)),
        "u16" => Some(HirType::Int(IntKind::U16)),
        "u32" => Some(HirType::Int(IntKind::U32)),
        "u64" => Some(HirType::Int(IntKind::U64)),
        "u128" => Some(HirType::Int(IntKind::U128)),
        "usize" => Some(HirType::Int(IntKind::Usize)),
        "f32" => Some(HirType::Float(FloatKind::F32)),
        "f64" | "float" => Some(HirType::Float(FloatKind::F64)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bf_diagnostics::SourceDb;
    use bf_syntax::parse_source;

    fn check(src: &str) -> (HirProgram, DiagnosticBag, SourceDb) {
        let mut db = SourceDb::new();
        let id = db.add_str("test.bf", src);
        let mut diags = DiagnosticBag::new();
        let ast = parse_source(&db, id, &mut diags);
        assert!(!diags.has_errors(), "parse failed:\n{}", diags.render_all(&db));
        let hir = check_program(&ast, &mut diags);
        (hir, diags, db)
    }

    #[test]
    fn numeric_widening_and_integer_first_join() {
        assert_eq!(
            numeric_join(&HirType::Int(IntKind::U16), &HirType::Int(IntKind::I16)),
            Some(HirType::Int(IntKind::I32))
        );
        assert_eq!(
            numeric_join(&HirType::Int(IntKind::U32), &HirType::Int(IntKind::I32)),
            Some(HirType::Int(IntKind::I64))
        );
        assert_eq!(
            numeric_join(&HirType::Int(IntKind::U64), &HirType::Int(IntKind::I64)),
            Some(HirType::Int(IntKind::I128))
        );
        assert_eq!(
            numeric_join(&HirType::Int(IntKind::I32), &HirType::Float(FloatKind::F32)),
            None
        );
        assert_eq!(
            numeric_join(&HirType::Int(IntKind::I64), &HirType::Float(FloatKind::F64)),
            None
        );
        assert_eq!(
            numeric_join(&HirType::Int(IntKind::U128), &HirType::Int(IntKind::I128)),
            None
        );

        let (hir, diags, db) = check(
            r#"
fn test_widen(a: u16, b: i16) -> i64 {
    let c = a + b
    c
}
"#,
        );
        assert!(!diags.has_errors(), "{}", diags.render_all(&db));
        assert_eq!(hir.functions[0].ret_ty, HirType::Int(IntKind::I64));
    }

    #[test]
    fn purity_enforcement() {
        let (_, diags, _) = check(
            r#"
fn pure_bad() {
    io.println("nope")
}
"#,
        );
        assert!(diags.items().iter().any(|d| d.code == "E_EFFECT_IN_PURE_FN"));

        let (hir, diags, db) = check(
            r#"
effect fn helper() {
    io.println("ok")
}
effect fn caller() {
    helper()
}
"#,
        );
        assert!(!diags.has_errors(), "{}", diags.render_all(&db));
        assert!(hir.functions[1].effects.contains(&EffectTag::Io));
    }

    #[test]
    fn hm_unannotated_fn_inference() {
        let (hir, diags, db) = check(
            r#"
fn clamp(x, lo, hi) {
    if x < lo { lo } else if x > hi { hi } else { x }
}
fn main() -> Int {
    clamp(15, 0, 10)
}
"#,
        );
        assert!(!diags.has_errors(), "{}", diags.render_all(&db));
        assert_eq!(hir.functions[0].ret_ty, HirType::Int(IntKind::I64));
    }

    #[test]
    fn shadow_outer_mut_warns() {
        let (_, diags, _) = check(
            r#"
fn main() -> Int {
    let mut count = 0
    if true {
        let count = 5
    }
    count
}
"#,
        );
        assert!(!diags.has_errors());
        assert!(diags.items().iter().any(|d| d.code == "W_SHADOW_OUTER_MUT"));
    }

    #[test]
    fn spec_examples_packet_and_testing_typecheck() {
        // Exact `LANGUAGE.md §3.1` packet parser/builder + `RUNTIME.md §6.1` rc_stats test.
        let (_, diags, db) = check(
            r#"
use std::testing
use std::collections::{Vec, Map}
use std::mem::RawVal

fn parse_and_build_packet(raw: Bytes) -> [#Ok(Bytes) | #OutOfBounds | #InvalidUtf8(usize)] {
    let magic = raw.slice(0..4)?
    let payload_len = raw.read_u32_be(4)?
    let body = raw.slice(8..(8 + payload_len))?
    let title = Str.from_utf8(body)?

    let mut out = Bytes.with_capacity(64)
    out.append(magic)
    out.write_u32_be(title.len().trunc_to_u32())
    out.append(Bytes.from(title))
    #Ok(out)
}

effect fn test_fbip_and_stats() {
    let stats = testing.rc_stats(effect fn() {
        let mut v = Vec.with_capacity[Int](4)
        v.push(1)
        v.push(2)
    })
    testing.assert_eq(stats.live_bytes, 0)?
    testing.assert_eq(stats.allocs, stats.frees)?
    #Ok(())
}
"#,
        );
        assert!(!diags.has_errors(), "{}", diags.render_all(&db));
    }

    #[test]
    fn disjoint_place_and_sibling_mutation_rejected() {
        // 1. Overlapping `mut` arguments `swap(mut a, mut a)` -> E_MUT_ALIAS
        let (_, diags1, _) = check(
            r#"
fn swap_vecs(mut a: Vec[Int], mut b: Vec[Int]) {}
fn bad() {
    let mut v = Vec.new[Int]()
    swap_vecs(mut v, mut v)
}
"#,
        );
        assert!(diags1.items().iter().any(|d| d.code == "E_MUT_ALIAS"));

        // 2. Sibling mutation in call arg `foo(mut b, { b.push(1); 0 })` -> E_MUT_ALIAS
        let (_, diags2, _) = check(
            r#"
fn take(mut b: Vec[Int], n: Int) {}
fn bad() {
    let mut b = Vec.new[Int]()
    take(mut b, { b.push(1); 0 })
}
"#,
        );
        assert!(diags2.items().iter().any(|d| d.code == "E_MUT_ALIAS"));

        // 3. Sibling mutation in index assignment `v[0] = { v.push(9); 42 }` -> E_MUT_ALIAS
        let (_, diags3, _) = check(
            r#"
fn bad() {
    let mut v = Vec.new[Int]()
    v.push(1)
    v[0] = { v.push(9); 42 }
}
"#,
        );
        assert!(diags3.items().iter().any(|d| d.code == "E_MUT_ALIAS"));

        // 4. Read-only aliasing (`b.append(b)`) MUST BE ALLOWED (CoW safe!).
        let (_, diags4, db4) = check(
            r#"
fn ok() {
    let mut b = Bytes.from("hi")
    b.append(b)
}
"#,
        );
        assert!(!diags4.has_errors(), "{}", diags4.render_all(&db4));

        // 5. Missing explicit call-site `mut` -> E_MISSING_MUT_ARG
        let (_, diags5, _) = check(
            r#"
fn bump(mut x: Int) { x = x + 1 }
fn bad() {
    let mut n = 0
    bump(n)
}
"#,
        );
        assert!(diags5.items().iter().any(|d| d.code == "E_MISSING_MUT_ARG"));
    }
}
