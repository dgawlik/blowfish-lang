//! Stage 2: Hindley-Milner Type & Effect Inference for Blowfish Sprint 1.
//!
//! Responsibilities:
//! - HM type inference for core scalars (`Int`/`i64`, `Float`/`f64`, `i8..i128`, `u8..u128`,
//!   `isize`, `usize`, `f32`, `f64`, `Bool`, `Char`, `Str`, `Unit`, `Never`, and `[#Ok(T) | #Overflow]`).
//! - Site-local lossless numeric widening and integer-first deterministic join (`LANGUAGE.md §3.1`).
//! - Checked (`try_to_*`) and truncating (`trunc_to_*`) downcasts.
//! - Pure `fn` vs `effect fn` / `effect<...>` enforcement and inter-procedural effect inference.
//! - Shadowing guardrail (`W_SHADOW_OUTER_MUT`) and `main` signature validation.

pub mod widening;

use bf_diagnostics::{DiagnosticBag, Span};
use bf_hir::*;
use bf_syntax::ast::{self, BinaryOp, UnaryOp};
use std::collections::{BTreeSet, HashMap, HashSet};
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
    /// `[#Ok(inner) | #Overflow]` whose inner type may still be a type variable.
    CheckedOverflow(Box<Ty>),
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
    fn unit() -> Self {
        Ty::Concrete(HirType::Unit)
    }
    fn never() -> Self {
        Ty::Concrete(HirType::Never)
    }
}

/// Union-find / substitution table for HM inference variables.
#[derive(Default)]
struct TypeSubst {
    next_var: u32,
    bindings: HashMap<u32, Ty>,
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

    fn resolve(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Var(id) | Ty::IntLit(id) | Ty::FloatLit(id) => {
                if let Some(bound) = self.bindings.get(id) {
                    self.resolve(bound)
                } else {
                    ty.clone()
                }
            }
            Ty::CheckedOverflow(inner) => Ty::CheckedOverflow(Box::new(self.resolve(inner))),
            Ty::Concrete(_) => ty.clone(),
        }
    }

    fn occurs(&self, id: u32, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Var(other) | Ty::IntLit(other) | Ty::FloatLit(other) => other == id,
            Ty::CheckedOverflow(inner) => self.occurs(id, &inner),
            Ty::Concrete(_) => false,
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
            (Ty::CheckedOverflow(ia), Ty::CheckedOverflow(ib)) => {
                let inner = self.unify_exact(&ia, &ib)?;
                Ok(Ty::CheckedOverflow(Box::new(inner)))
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
            Ty::CheckedOverflow(inner) => Ok(HirType::CheckedOverflow(Box::new(
                self.finalize(&inner)?,
            ))),
            Ty::Var(id) => Err(format!("could not infer concrete type for ?T{id}")),
        }
    }

    fn format_ty(&self, ty: &Ty) -> String {
        match self.resolve(ty) {
            Ty::Concrete(h) => h.to_string(),
            Ty::Var(id) => format!("?T{id}"),
            Ty::IntLit(_) => "{integer}".to_string(),
            Ty::FloatLit(_) => "{float}".to_string(),
            Ty::CheckedOverflow(inner) => format!("[#Ok({}) | #Overflow]", self.format_ty(&inner)),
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
    While {
        cond: TypedExpr,
        body: TypedBlock,
        span: Span,
    },
    Expr(TypedExpr),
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
    UnitLit,
    Local(LocalId, String),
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
        args: Vec<(TypedExpr, Ty)>,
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
        cur_fn_idx: 0,
        cur_ret_ty: Ty::unit(),
        next_local_id: 0,
        scopes: Vec::new(),
        loops: Vec::new(),
        shadow_candidates: Vec::new(),
        outer_mut_used_after_shadow: HashSet::new(),
    };
    // `std::io` is available either via `use std::io` or implicitly as `io` in Sprint 1
    // scripts, matching `io.println(...)` examples in LANGUAGE.md.
    checker
        .imported_modules
        .insert("io".to_string(), vec!["std".to_string(), "io".to_string()]);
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
                    let alias = u
                        .alias
                        .as_ref()
                        .map(|a| a.node.clone())
                        .unwrap_or_else(|| parts.last().cloned().unwrap_or_default());
                    self.imported_modules.insert(alias, parts);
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
                if !matches!(
                    ret_ty,
                    HirType::Unit
                        | HirType::Never
                        | HirType::Int(IntKind::I32)
                        | HirType::Int(IntKind::I64)
                ) {
                    self.diags.error(
                        "E_INVALID_MAIN_RETURN",
                        format!(
                            "`main` must return `Unit`, `i32`, or `Int` (`i64`), found `{ret_ty}`"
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

        HirProgram {
            functions: hir_fns,
            main_fn,
        }
    }

    fn resolve_type_expr(&mut self, te: &ast::TypeExpr) -> Ty {
        match &te.kind {
            ast::TypeExprKind::Unit => Ty::unit(),
            ast::TypeExprKind::Named { path, args } => {
                if !args.is_empty() {
                    self.diags.error(
                        "E_UNSUPPORTED_TYPE_ARGS",
                        "generic type arguments are not yet supported in Sprint 1",
                        te.span,
                    );
                }
                let name = path.last().map(|s| s.as_str()).unwrap_or("");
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
                // Recognize `[#Ok(T) | #Overflow]` in either arm order.
                let mut ok_ty = None;
                let mut has_overflow = false;
                let mut valid = arms.len() == 2;
                for arm in arms {
                    if arm.tag == "Ok" && arm.payload.len() == 1 {
                        ok_ty = Some(self.resolve_type_expr(&arm.payload[0]));
                    } else if arm.tag == "Overflow" && arm.payload.is_empty() {
                        has_overflow = true;
                    } else {
                        valid = false;
                    }
                }
                if valid && has_overflow && let Some(inner) = ok_ty {
                    Ty::CheckedOverflow(Box::new(inner))
                } else {
                    self.diags.error(
                        "E_UNSUPPORTED_VARIANT_TYPE",
                        "Sprint 1 only supports `[#Ok(T) | #Overflow]` checked-downcast variant types",
                        te.span,
                    );
                    self.subst.fresh_var()
                }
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
                let binding = self.lookup_local(&target.node);
                let (id, target_ty) = match binding {
                    Some(b) => {
                        if !b.is_mut {
                            self.diags.error(
                                "E_IMMUTABLE_ASSIGN",
                                format!(
                                    "cannot assign to immutable binding `{}`; declare it with `let mut {}`",
                                    target.node, target.node
                                ),
                                target.span,
                            );
                        }
                        (b.id, b.ty)
                    }
                    None => {
                        self.diags.error(
                            "E_UNKNOWN_IDENT",
                            format!("cannot assign to undefined variable `{}`", target.node),
                            target.span,
                        );
                        (LocalId(u32::MAX), self.subst.fresh_var())
                    }
                };
                let val_expr = self.check_expr(value, Some(&target_ty));
                self.coerce_or_error(&val_expr.ty, &target_ty, value.span);
                TypedStmt::Assign {
                    id,
                    name: target.node.clone(),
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
            ast::ExprKind::UnitLit => TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: Ty::unit(),
                span: expr.span,
            },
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
            ast::ExprKind::Tag { name, .. } => {
                self.diags.error(
                    "E_UNSUPPORTED_TAG_CONSTRUCTOR",
                    format!(
                        "direct `#{name}` construction is implemented in Sprint 3; Sprint 1 supports `#Ok`/`#Overflow` via `try_to_*`"
                    ),
                    expr.span,
                );
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span: expr.span,
                }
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
            ast::ExprKind::Call { callee, args } => self.check_call(callee, args, expr.span),
            ast::ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.check_method_call(receiver, method, args, expr.span),
            ast::ExprKind::FieldAccess { receiver: _, field } => {
                self.diags.error(
                    "E_UNKNOWN_FIELD",
                    format!("field access `.{}` is not supported on Sprint 1 scalar types", field.node),
                    expr.span,
                );
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span: expr.span,
                }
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
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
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
                    && !matches!(h, HirType::Char | HirType::Never)
                {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("ordering comparison requires numeric or `Char` operands, found `{h}`"),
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

    fn check_call(&mut self, callee: &ast::Expr, args: &[ast::Expr], span: Span) -> TypedExpr {
        // Handle `std::io::println(...)`, `io::println(...)`, etc.
        if let ast::ExprKind::Path(parts) = &callee.kind {
            if parts.len() >= 2 && parts[parts.len() - 2] == "io" {
                let method = parts.last().unwrap().as_str();
                return self.check_io_call(method, args, span);
            }
        }

        let ast::ExprKind::Ident(name) = &callee.kind else {
            self.diags.error(
                "E_INVALID_CALLEE",
                "indirect function calls are not yet supported in Sprint 1",
                callee.span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: self.subst.fresh_var(),
                span,
            };
        };

        // Built-in pure intrinsics: `panic`, `bit_and`, `bit_or`, `bit_xor`, `bit_not`, `shl`, `shr`.
        match name.as_str() {
            "panic" => {
                if args.len() != 1 {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!("`panic` expects 1 argument (`Str`), found {}", args.len()),
                        span,
                    );
                }
                let mut targs = Vec::new();
                if let Some(a) = args.first() {
                    let ta = self.check_expr(a, Some(&Ty::str()));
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
                let a = self.check_expr(&args[0], None);
                let b = self.check_expr(&args[1], Some(&a.ty));
                let ty = if matches!(intr, Intrinsic::Shl | Intrinsic::Shr) {
                    // For shifts, coerce shift count to the LHS integer type (or join).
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
                let a = self.check_expr(&args[0], None);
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

        // User-defined function call.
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
        let callee_params: Vec<Ty> = self.fn_sigs[callee_id.0 as usize]
            .params
            .iter()
            .map(|(_, _, _, t)| t.clone())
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
            let expected_ty = callee_params.get(idx).cloned();
            let ta = self.check_expr(arg_ast, expected_ty.as_ref());
            if let Some(exp) = expected_ty {
                self.coerce_or_error(&ta.ty, &exp, arg_ast.span);
                typed_args.push((ta, exp));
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
        args: &[ast::Expr],
        span: Span,
    ) -> TypedExpr {
        // Module-qualified call like `io.println(...)`, `io.eprintln(...)`, `io.exit(...)`.
        if let ast::ExprKind::Ident(mod_name) = &receiver.kind
            && self.lookup_local(mod_name).is_none()
            && let Some(path) = self.imported_modules.get(mod_name).cloned()
            && path == ["std", "io"]
        {
            return self.check_io_call(&method.node, args, span);
        }

        let recv = self.check_expr(receiver, None);

        // Built-in explicit downcasts: `x.trunc_to_<prim>()` and `x.try_to_<int>()`.
        if let Some(suffix) = method.node.strip_prefix("trunc_to_") {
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

        self.diags.error(
            "E_UNKNOWN_METHOD",
            format!(
                "no method `{}` found on type `{}`",
                method.node,
                self.subst.format_ty(&recv.ty)
            ),
            method.span,
        );
        TypedExpr {
            kind: TypedExprKind::UnitLit,
            ty: self.subst.fresh_var(),
            span,
        }
    }

    fn check_io_call(&mut self, method: &str, args: &[ast::Expr], span: Span) -> TypedExpr {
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
                let arg = self.check_expr(&args[0], None);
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
                let code = self.check_expr(&args[0], Some(&Ty::int(IntKind::I64)));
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
        let inner_ty = match self.subst.resolve(&scrut_t.ty) {
            Ty::CheckedOverflow(inner) => *inner,
            other => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "`if let` in Sprint 1 requires `[#Ok(T) | #Overflow]`, found `{}`",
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
        if let Ty::CheckedOverflow(inner_ty) = self.subst.resolve(&scrut_t.ty) {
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

    /// Site-local coercion check: accepts `Never -> T`, exact unification, or lossless numeric
    /// widening `from -> to` per LANGUAGE.md §3.1.
    fn coerce_or_error(&mut self, from: &Ty, to: &Ty, span: Span) {
        let f = self.subst.resolve(from);
        let t = self.subst.resolve(to);
        if matches!(f, Ty::Concrete(HirType::Never)) {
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
        if can_widen(&expr.ty, target) {
            let from = expr.ty.clone();
            let span = expr.span;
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
            TypedStmt::While { cond, body, span } => {
                let c = self.materialize_expr(cond);
                let b = self.materialize_block(body, Some(&HirType::Unit));
                HirStmt::While {
                    cond: c,
                    body: b,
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
                for (a, param_ty) in args {
                    let pt = self.finalize_or_error(&param_ty, a.span);
                    let ha = self.materialize_expr(a);
                    hargs.push(self.wrap_widen(ha, &pt));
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
}
