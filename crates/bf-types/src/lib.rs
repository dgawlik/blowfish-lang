//! Stage 2 & Stage 3: Hindley-Milner Type & Effect Inference, Static Row Polymorphism,
//! Nominal/Opaque/Alias Types, Flow-Sensitive Smart-Casts, Pattern Exhaustiveness,
//! and Stage 3 Monomorphization (`LANGUAGE.md §3, §5, §8.1–§8.2`).

pub mod aliasing;
mod builtins;
mod concurrency;
mod const_eval;
mod ffi;
mod interfaces;
mod meta;
mod mono;
mod os;
mod overload;
mod patterns;
mod smart_cast;
pub mod widening;

use bf_diagnostics::{DiagnosticBag, SourceId, Span};
use bf_hir::*;
use bf_syntax::ast::{self, BinaryOp, UnaryOp};
use const_eval::ConstDim;
use smart_cast::{SmartCastState, analyze_cond_refinements, extract_ast_smart_place};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use widening::{can_widen, numeric_join};

/// Identifier for a source module within a multi-module compilation unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleId(pub u32);

/// Single parsed module passed to `check_modules`.
pub struct ModuleInput<'a> {
    pub name: String,
    pub program: &'a ast::Program,
}

/// Identifier for a nominal `type` or `opaque type` declaration prior to monomorphization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct NominalDefId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordFieldTy {
    /// Value type of the field. For optional `port?: Int`, `ty` is already flattened `Int?`.
    pub ty: Ty,
    pub optional: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum NominalBodyKind {
    Record(Vec<(String, RecordFieldTy)>),
    Adt(BTreeMap<String, Vec<Ty>>),
    Newtype(Ty),
}

/// Ordered explicit generic parameter specification for functions, nominal types, and aliases.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) enum GenericParamSpec {
    Type {
        name: String,
        var: u32,
    },
    Const {
        name: String,
        var: u32,
    },
    Row {
        name: String,
        var: u32,
        lacks: BTreeSet<String>,
    },
    Effect {
        name: String,
        var: u32,
    },
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct NominalDef {
    pub id: NominalDefId,
    pub module_id: ModuleId,
    pub name: String,
    pub is_pub: bool,
    pub is_opaque: bool,
    pub type_params: Vec<String>,
    /// HM `Ty::Var` IDs representing the nominal type's generic type parameters inside `body`.
    pub type_param_vars: Vec<u32>,
    /// HM `ConstDim::Var` IDs representing the nominal type's `const N: usize` parameters inside `body`.
    pub const_param_vars: Vec<u32>,
    /// Ordered explicit generic params (`Type` and `Const`) matching declaration syntax.
    pub explicit_params: Vec<GenericParamSpec>,
    pub body: NominalBodyKind,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct AliasEntry {
    module_id: ModuleId,
    is_pub: bool,
    decl: ast::AliasDecl,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct ConstEntry {
    pub module_id: ModuleId,
    pub name: String,
    pub is_pub: bool,
    pub ty: Ty,
    pub value: HirConstVal,
    /// Optional index into `rodata_consts` for composite / `Str` / `Array[u8]` constants.
    pub rodata_id: Option<usize>,
    pub span: Span,
}

/// Internal HM type representation with unification variables & row tails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ty {
    Concrete(HirType),
    /// Unconstrained HM type variable.
    Var(u32),
    /// Integer literal variable (unifies with any `IntKind`; defaults to `i64`).
    IntLit(u32),
    /// Float literal variable (unifies with `f32`/`f64`; defaults to `f64`).
    FloatLit(u32),
    DynArray(Box<Ty>),
    Weak(Box<Ty>),
    Handle(HandleKind, Box<Ty>, Box<Ty>),
    RawVal(Box<Ty>),
    /// Flat nullable `T?` (`T?? == T?`, `LANGUAGE.md §3.2`).
    Nullable(Box<Ty>),
    Range(RangeKind, Option<Box<Ty>>),
    /// `[#Ok(inner) | #Overflow]` checked-downcast result (preserved for Sprint 1 goldens).
    CheckedOverflow(Box<Ty>),
    /// Structural `#Tag` variant supporting multi-payload arms (`Vec<Ty>`) and open row tail.
    Variant {
        arms: BTreeMap<String, Vec<Ty>>,
        open_var: Option<u32>,
    },
    /// Structural / row-polymorphic record (`{ f: T, g?: U, ..r }`).
    Record {
        fields: BTreeMap<String, RecordFieldTy>,
        tail: Option<u32>,
    },
    Tuple(Vec<Ty>),
    Array(Box<Ty>, ConstDim),
    /// Nominal `type` or `opaque type` applied to generic type & const arguments (`User`, `Matrix[Int, 4, 4]`).
    Nominal {
        def_id: NominalDefId,
        args: Vec<Ty>,
        const_args: Vec<ConstDim>,
    },
    /// First-class function / closure type with an HM effect row variable (`LANGUAGE.md §3.7, §5.3`).
    Fn {
        inout: bool,
        params: Vec<Ty>,
        ret: Box<Ty>,
        effect: u32,
    },
}

impl Ty {
    pub(crate) fn int(k: IntKind) -> Self {
        Ty::Concrete(HirType::Int(k))
    }
    pub(crate) fn float(k: FloatKind) -> Self {
        Ty::Concrete(HirType::Float(k))
    }
    pub(crate) fn bool() -> Self {
        Ty::Concrete(HirType::Bool)
    }
    pub(crate) fn char() -> Self {
        Ty::Concrete(HirType::Char)
    }
    pub(crate) fn str() -> Self {
        Ty::Concrete(HirType::Str)
    }
    pub(crate) fn rc_stats() -> Self {
        Ty::Concrete(HirType::RcStats)
    }
    pub(crate) fn unit() -> Self {
        Ty::Concrete(HirType::Unit)
    }
    pub(crate) fn never() -> Self {
        Ty::Concrete(HirType::Never)
    }
    pub(crate) fn nullable(inner: Ty) -> Self {
        match inner {
            Ty::Nullable(_) | Ty::Concrete(HirType::Nullable(_)) => inner,
            other => Ty::Nullable(Box::new(other)),
        }
    }
    pub(crate) fn ok_err(ok_ty: Ty, err_tag: &str, err_ty: Option<Ty>) -> Self {
        let mut arms = BTreeMap::new();
        arms.insert("Ok".to_string(), vec![ok_ty]);
        arms.insert(err_tag.to_string(), err_ty.into_iter().collect());
        Ty::Variant {
            arms,
            open_var: None,
        }
    }
    pub(crate) fn testing_result() -> Self {
        Ty::ok_err(Ty::unit(), "Fail", Some(Ty::str()))
    }
}

/// Union-find state for a record row variable (`..r`).
#[derive(Debug, Clone)]
pub(crate) enum RecordRowState {
    Open {
        lacks: BTreeSet<String>,
    },
    Link(u32),
    Bound {
        fields: BTreeMap<String, RecordFieldTy>,
        tail: Option<u32>,
    },
    /// Bound directly to a concrete non-opaque nominal record (`ServerConfig`, `TreeNode[Int]`).
    Nominal {
        def_id: NominalDefId,
        args: Vec<Ty>,
        const_args: Vec<ConstDim>,
        fields: BTreeMap<String, RecordFieldTy>,
    },
}

/// Union-find state for an open variant row variable (`| ..r`).
#[derive(Debug, Clone)]
pub(crate) enum VariantRowState {
    Open {
        arms: BTreeMap<String, Vec<Ty>>,
    },
    Link(u32),
    Closed(BTreeMap<String, Vec<Ty>>),
}

/// Union-find state for a first-class function effect row (`<>`, `<io>`, or polymorphic `e`).
#[derive(Debug, Clone)]
pub(crate) enum EffectRowState {
    /// Open polymorphic effect row variable `e` (pure if `concrete` remains empty).
    Open {
        concrete: EffectSet,
    },
    /// Fixed closed effect ceiling/row (e.g., `Closed({})` for pure `fn(...)`, `Closed({io})` for `effect<io> fn`).
    Closed(EffectSet),
    Link(u32),
}

/// Union-find / substitution table for HM type, const, record-row, variant-row, and effect-row variables.
#[derive(Default)]
pub(crate) struct TypeSubst {
    next_var: u32,
    pub bindings: HashMap<u32, Ty>,
    pub const_bindings: HashMap<u32, ConstDim>,
    pub deferred_const_eqs: Vec<(ConstDim, ConstDim, Span)>,
    pub record_rows: HashMap<u32, RecordRowState>,
    pub variant_rows: HashMap<u32, VariantRowState>,
    pub effect_rows: HashMap<u32, EffectRowState>,
    /// Tracks open-variant row narrowing: `narrowed_root -> (parent_row_id, excluded_tags)`.
    pub variant_narrow_links: HashMap<u32, (u32, BTreeSet<String>)>,
}

impl TypeSubst {
    pub(crate) fn fresh_var_id(&mut self) -> u32 {
        let id = self.next_var;
        self.next_var += 1;
        id
    }

    pub(crate) fn fresh_var(&mut self) -> Ty {
        Ty::Var(self.fresh_var_id())
    }

    pub(crate) fn fresh_int_lit(&mut self) -> Ty {
        Ty::IntLit(self.fresh_var_id())
    }

    pub(crate) fn fresh_float_lit(&mut self) -> Ty {
        Ty::FloatLit(self.fresh_var_id())
    }

    pub(crate) fn fresh_const_var(&mut self) -> ConstDim {
        ConstDim::Var(self.fresh_var_id())
    }

    pub(crate) fn fresh_effect_row_open(&mut self, initial: EffectSet) -> u32 {
        let id = self.fresh_var_id();
        self.effect_rows
            .insert(id, EffectRowState::Open { concrete: initial });
        id
    }

    pub(crate) fn fresh_effect_row_closed(&mut self, set: EffectSet) -> u32 {
        let id = self.fresh_var_id();
        self.effect_rows.insert(id, EffectRowState::Closed(set));
        id
    }

    pub(crate) fn find_effect_row(&self, mut id: u32) -> u32 {
        let mut hops = 0;
        while let Some(EffectRowState::Link(next)) = self.effect_rows.get(&id) {
            if *next == id || hops > 128 {
                break;
            }
            id = *next;
            hops += 1;
        }
        id
    }

    /// Returns `(concrete_effects, is_open)` for an effect row variable.
    pub(crate) fn effect_row_info(&self, id: u32) -> (EffectSet, bool) {
        let root = self.find_effect_row(id);
        match self.effect_rows.get(&root) {
            Some(EffectRowState::Open { concrete }) => (concrete.clone(), true),
            Some(EffectRowState::Closed(set)) => (set.clone(), false),
            _ => (EffectSet::new(), true),
        }
    }

    pub(crate) fn add_effect_to_row(&mut self, id: u32, eff: EffectTag) -> Result<(), EffectTag> {
        let root = self.find_effect_row(id);
        match self.effect_rows.get_mut(&root) {
            Some(EffectRowState::Open { concrete }) => {
                concrete.insert(eff);
                Ok(())
            }
            Some(EffectRowState::Closed(set)) => {
                if set.contains(&eff) {
                    Ok(())
                } else {
                    Err(eff)
                }
            }
            _ => {
                let mut concrete = EffectSet::new();
                concrete.insert(eff);
                self.effect_rows
                    .insert(root, EffectRowState::Open { concrete });
                Ok(())
            }
        }
    }

    /// Exact effect row unification (used inside invariant positions like `Vec[fn(...) -> ...]`).
    pub(crate) fn unify_effect_rows(&mut self, a: u32, b: u32) -> Result<u32, ()> {
        let ra = self.find_effect_row(a);
        let rb = self.find_effect_row(b);
        if ra == rb {
            return Ok(ra);
        }
        let sa = self.effect_rows.get(&ra).cloned();
        let sb = self.effect_rows.get(&rb).cloned();
        match (sa, sb) {
            (Some(EffectRowState::Closed(ea)), Some(EffectRowState::Closed(eb))) => {
                if ea == eb {
                    self.effect_rows.insert(rb, EffectRowState::Link(ra));
                    Ok(ra)
                } else {
                    Err(())
                }
            }
            (Some(EffectRowState::Closed(ec)), Some(EffectRowState::Open { concrete })) => {
                if !concrete.is_subset(&ec) {
                    return Err(());
                }
                self.effect_rows.insert(rb, EffectRowState::Link(ra));
                Ok(ra)
            }
            (Some(EffectRowState::Open { concrete }), Some(EffectRowState::Closed(ec))) => {
                if !concrete.is_subset(&ec) {
                    return Err(());
                }
                self.effect_rows.insert(ra, EffectRowState::Link(rb));
                Ok(rb)
            }
            (
                Some(EffectRowState::Open { concrete: mut ea }),
                Some(EffectRowState::Open { concrete: eb }),
            ) => {
                ea.extend(eb);
                self.effect_rows
                    .insert(ra, EffectRowState::Open { concrete: ea });
                self.effect_rows.insert(rb, EffectRowState::Link(ra));
                Ok(ra)
            }
            _ => {
                self.effect_rows.insert(rb, EffectRowState::Link(ra));
                Ok(ra)
            }
        }
    }

    /// Site-local effect subtyping (`actual <= expected`): allows passing a pure `fn` into an
    /// `effect<io> fn` or effect-polymorphic `effect<e> fn`, while rejecting effectful `fn` into pure `fn`.
    pub(crate) fn unify_effect_sub(&mut self, actual: u32, expected: u32) -> Result<(), ()> {
        let ra = self.find_effect_row(actual);
        let re = self.find_effect_row(expected);
        if ra == re {
            return Ok(());
        }
        let (ea, a_open) = self.effect_row_info(ra);
        let (ee, e_open) = self.effect_row_info(re);
        if !e_open {
            // Expected is closed (e.g. pure `<>` or `effect<io>`): actual's effects must be subset!
            if !ea.is_subset(&ee) {
                return Err(());
            }
            if a_open {
                // Constrain open `actual` so it can never exceed closed `expected`.
                self.effect_rows.insert(ra, EffectRowState::Link(re));
            }
            Ok(())
        } else if !a_open {
            // Actual is closed (e.g. pure `<>` or `<io>`), expected is open `e`:
            // propagate actual's concrete effects into `e` (keeping `e` pure if `ea` is empty!).
            let mut merged = ee;
            merged.extend(ea);
            self.effect_rows
                .insert(re, EffectRowState::Open { concrete: merged });
            Ok(())
        } else {
            // Both open: link together so effects flow between them!
            let mut merged = ea;
            merged.extend(ee);
            self.effect_rows
                .insert(re, EffectRowState::Open { concrete: merged });
            self.effect_rows.insert(ra, EffectRowState::Link(re));
            Ok(())
        }
    }

    pub(crate) fn resolve_const_dim_lossy(&self, dim: &ConstDim) -> ConstDim {
        dim.resolve_and_simplify(&self.const_bindings)
            .unwrap_or_else(|_| dim.clone())
    }

    pub(crate) fn unify_const_dim(&mut self, a: &ConstDim, b: &ConstDim) -> Result<ConstDim, ()> {
        let ra = a.resolve_and_simplify(&self.const_bindings).map_err(|_| ())?;
        let rb = b.resolve_and_simplify(&self.const_bindings).map_err(|_| ())?;
        if ra == rb {
            return Ok(ra);
        }
        match (&ra, &rb) {
            (ConstDim::Var(id), other) | (other, ConstDim::Var(id)) => {
                if other.contains_var(*id) {
                    return Err(());
                }
                self.const_bindings.insert(*id, other.clone());
                Ok(other.clone())
            }
            // Linear solve: `Var(v) + k == Concrete(c)` => `v = c - k`
            (ConstDim::Add(lhs, rhs), ConstDim::Concrete(c))
            | (ConstDim::Concrete(c), ConstDim::Add(lhs, rhs)) => {
                if let (ConstDim::Var(v), ConstDim::Concrete(k)) = (lhs.as_ref(), rhs.as_ref()) {
                    let solved = c.checked_sub(*k).ok_or(())?;
                    self.const_bindings.insert(*v, ConstDim::Concrete(solved));
                    return Ok(ConstDim::Concrete(*c));
                }
                Err(())
            }
            // Linear solve: `Var(v) - k == Concrete(c)` => `v = c + k`
            (ConstDim::Sub(lhs, rhs), ConstDim::Concrete(c))
            | (ConstDim::Concrete(c), ConstDim::Sub(lhs, rhs)) => {
                if let (ConstDim::Var(v), ConstDim::Concrete(k)) = (lhs.as_ref(), rhs.as_ref()) {
                    let solved = c.checked_add(*k).ok_or(())?;
                    self.const_bindings.insert(*v, ConstDim::Concrete(solved));
                    return Ok(ConstDim::Concrete(*c));
                }
                Err(())
            }
            (ConstDim::Concrete(x), ConstDim::Concrete(y)) => {
                if x == y {
                    Ok(ConstDim::Concrete(*x))
                } else {
                    Err(())
                }
            }
            // Both symbolic compound expressions (e.g. `(N + 1)` vs `(M + 1)` or `(A + B)` vs `(B + A)`):
            // defer exact verification to Stage 3 monomorphization when all const vars are concrete!
            _ => {
                self.deferred_const_eqs
                    .push((ra.clone(), rb, Span::dummy(SourceId(0))));
                Ok(ra)
            }
        }
    }

    pub(crate) fn fresh_record_row(&mut self, lacks: BTreeSet<String>) -> u32 {
        let id = self.fresh_var_id();
        self.record_rows.insert(id, RecordRowState::Open { lacks });
        id
    }

    pub(crate) fn find_record_row(&self, mut id: u32) -> u32 {
        let mut hops = 0;
        while let Some(RecordRowState::Link(next)) = self.record_rows.get(&id) {
            if *next == id || hops > 128 {
                break;
            }
            id = *next;
            hops += 1;
        }
        id
    }

    pub(crate) fn record_row_lacks(&self, id: u32) -> BTreeSet<String> {
        let root = self.find_record_row(id);
        match self.record_rows.get(&root) {
            Some(RecordRowState::Open { lacks }) => lacks.clone(),
            _ => BTreeSet::new(),
        }
    }

    pub(crate) fn add_record_row_lacks(&mut self, id: u32, field: String) -> Result<(), String> {
        let root = self.find_record_row(id);
        match self.record_rows.get_mut(&root) {
            Some(RecordRowState::Open { lacks }) => {
                lacks.insert(field);
                Ok(())
            }
            Some(RecordRowState::Bound { fields, tail }) => {
                if fields.contains_key(&field) {
                    return Err(field);
                }
                if let Some(t) = *tail {
                    self.add_record_row_lacks(t, field)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn fresh_open_variant(&mut self, initial_arms: BTreeMap<String, Vec<Ty>>) -> Ty {
        let id = self.fresh_var_id();
        self.variant_rows.insert(
            id,
            VariantRowState::Open {
                arms: initial_arms.clone(),
            },
        );
        Ty::Variant {
            arms: initial_arms,
            open_var: Some(id),
        }
    }

    pub(crate) fn fresh_narrowed_variant_row(
        &mut self,
        parent: u32,
        excluded: BTreeSet<String>,
        initial_arms: BTreeMap<String, Vec<Ty>>,
    ) -> u32 {
        let id = self.fresh_var_id();
        self.variant_rows.insert(
            id,
            VariantRowState::Open {
                arms: initial_arms,
            },
        );
        self.variant_narrow_links
            .insert(id, (self.find_variant_row(parent), excluded));
        id
    }

    pub(crate) fn find_variant_row(&self, mut id: u32) -> u32 {
        let mut hops = 0;
        while let Some(VariantRowState::Link(next)) = self.variant_rows.get(&id) {
            if *next == id || hops > 128 {
                break;
            }
            id = *next;
            hops += 1;
        }
        id
    }

    pub(crate) fn close_variant_row(&mut self, id: u32) {
        let root = self.find_variant_row(id);
        if let Some(VariantRowState::Open { arms }) = self.variant_rows.get(&root).cloned() {
            self.variant_rows.insert(root, VariantRowState::Closed(arms));
        }
    }

    pub(crate) fn resolve(&self, ty: &Ty) -> Ty {
        self.resolve_depth(ty, 0)
    }

    fn resolve_depth(&self, ty: &Ty, depth: usize) -> Ty {
        if depth > 64 {
            return ty.clone();
        }
        match ty {
            Ty::Var(id) | Ty::IntLit(id) | Ty::FloatLit(id) => {
                if let Some(bound) = self.bindings.get(id) {
                    self.resolve_depth(bound, depth + 1)
                } else {
                    ty.clone()
                }
            }
            Ty::DynArray(inner) => Ty::DynArray(Box::new(self.resolve_depth(inner, depth + 1))),
            Ty::Handle(kind, k, v) => Ty::Handle(
                *kind,
                Box::new(self.resolve_depth(k, depth + 1)),
                Box::new(self.resolve_depth(v, depth + 1)),
            ),
            Ty::Weak(inner) => Ty::Weak(Box::new(self.resolve_depth(inner, depth + 1))),
            Ty::RawVal(inner) => Ty::RawVal(Box::new(self.resolve_depth(inner, depth + 1))),
            Ty::Nullable(inner) => Ty::nullable(self.resolve_depth(inner, depth + 1)),
            Ty::Range(kind, elem) => Ty::Range(
                *kind,
                elem.as_ref()
                    .map(|e| Box::new(self.resolve_depth(e, depth + 1))),
            ),
            Ty::CheckedOverflow(inner) => {
                Ty::CheckedOverflow(Box::new(self.resolve_depth(inner, depth + 1)))
            }
            Ty::Tuple(elems) => Ty::Tuple(
                elems
                    .iter()
                    .map(|e| self.resolve_depth(e, depth + 1))
                    .collect(),
            ),
            Ty::Array(elem, len) => Ty::Array(
                Box::new(self.resolve_depth(elem, depth + 1)),
                self.resolve_const_dim_lossy(len),
            ),
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => Ty::Nominal {
                def_id: *def_id,
                args: args
                    .iter()
                    .map(|a| self.resolve_depth(a, depth + 1))
                    .collect(),
                const_args: const_args
                    .iter()
                    .map(|c| self.resolve_const_dim_lossy(c))
                    .collect(),
            },
            Ty::Fn {
                inout,
                params,
                ret,
                effect,
            } => Ty::Fn {
                inout: *inout,
                params: params
                    .iter()
                    .map(|p| self.resolve_depth(p, depth + 1))
                    .collect(),
                ret: Box::new(self.resolve_depth(ret, depth + 1)),
                effect: self.find_effect_row(*effect),
            },
            Ty::Record { fields, tail } => {
                let mut merged: BTreeMap<String, RecordFieldTy> = fields
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            RecordFieldTy {
                                ty: self.resolve_depth(&v.ty, depth + 1),
                                optional: v.optional,
                            },
                        )
                    })
                    .collect();
                let mut cur_tail = *tail;
                let mut hops = 0;
                while let Some(rid) = cur_tail {
                    if hops > 64 {
                        break;
                    }
                    hops += 1;
                    let root = self.find_record_row(rid);
                    match self.record_rows.get(&root) {
                        Some(RecordRowState::Nominal {
                            def_id,
                            args,
                            const_args,
                            fields: nom_fields,
                        }) => {
                            let extends_with_new_field = merged
                                .iter()
                                .any(|(k, rf)| !rf.optional && !nom_fields.contains_key(k));
                            if !extends_with_new_field {
                                return Ty::Nominal {
                                    def_id: *def_id,
                                    args: args
                                        .iter()
                                        .map(|a| self.resolve_depth(a, depth + 1))
                                        .collect(),
                                    const_args: const_args
                                        .iter()
                                        .map(|c| self.resolve_const_dim_lossy(c))
                                        .collect(),
                                };
                            }
                            for (k, v) in nom_fields {
                                merged.entry(k.clone()).or_insert_with(|| RecordFieldTy {
                                    ty: self.resolve_depth(&v.ty, depth + 1),
                                    optional: v.optional,
                                });
                            }
                            cur_tail = None;
                            break;
                        }
                        Some(RecordRowState::Bound {
                            fields: more,
                            tail: next,
                        }) => {
                            for (k, v) in more {
                                merged.entry(k.clone()).or_insert_with(|| RecordFieldTy {
                                    ty: self.resolve_depth(&v.ty, depth + 1),
                                    optional: v.optional,
                                });
                            }
                            cur_tail = *next;
                        }
                        Some(RecordRowState::Open { .. }) | None => {
                            cur_tail = Some(root);
                            break;
                        }
                        Some(RecordRowState::Link(_)) => unreachable!(),
                    }
                }
                Ty::Record {
                    fields: merged,
                    tail: cur_tail,
                }
            }
            Ty::Variant { arms, open_var } => {
                let mut merged = arms.clone();
                let mut final_open = None;
                if let Some(oid) = open_var {
                    let root = self.find_variant_row(*oid);
                    // Include narrowed parent arms if this is a narrowed open row
                    if let Some((parent, excluded)) = self.variant_narrow_links.get(&root) {
                        let parent_root = self.find_variant_row(*parent);
                        if let Some(
                            VariantRowState::Open { arms: p_arms }
                            | VariantRowState::Closed(p_arms),
                        ) = self.variant_rows.get(&parent_root)
                        {
                            for (k, v) in p_arms {
                                if !excluded.contains(k) {
                                    merged.entry(k.clone()).or_insert_with(|| v.clone());
                                }
                            }
                        }
                    }
                    match self.variant_rows.get(&root) {
                        Some(VariantRowState::Open { arms: extra }) => {
                            for (k, v) in extra {
                                merged.entry(k.clone()).or_insert_with(|| v.clone());
                            }
                            final_open = Some(root);
                        }
                        Some(VariantRowState::Closed(extra)) => {
                            for (k, v) in extra {
                                merged.entry(k.clone()).or_insert_with(|| v.clone());
                            }
                            final_open = None;
                        }
                        _ => final_open = Some(root),
                    }
                }
                let resolved_arms = merged
                    .into_iter()
                    .map(|(k, ps)| {
                        (
                            k,
                            ps.into_iter()
                                .map(|t| self.resolve_depth(&t, depth + 1))
                                .collect(),
                        )
                    })
                    .collect();
                Ty::Variant {
                    arms: resolved_arms,
                    open_var: final_open,
                }
            }
            Ty::Concrete(_) => ty.clone(),
        }
    }

    pub(crate) fn occurs(&self, id: u32, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Var(other) | Ty::IntLit(other) | Ty::FloatLit(other) => other == id,
            Ty::DynArray(inner)
            | Ty::Weak(inner)
            | Ty::RawVal(inner)
            | Ty::Nullable(inner)
            | Ty::CheckedOverflow(inner)
            | Ty::Array(inner, _) => self.occurs(id, &inner),
            Ty::Handle(_, k, v) => self.occurs(id, &k) || self.occurs(id, &v),
            Ty::Range(_, Some(e)) => self.occurs(id, &e),
            Ty::Tuple(elems) => elems.iter().any(|e| self.occurs(id, e)),
            Ty::Nominal { args, .. } => args.iter().any(|a| self.occurs(id, a)),
            Ty::Fn { params, ret, .. } => {
                params.iter().any(|p| self.occurs(id, p)) || self.occurs(id, &ret)
            }
            Ty::Record { fields, .. } => fields.values().any(|f| self.occurs(id, &f.ty)),
            Ty::Variant { arms, .. } => arms
                .values()
                .any(|ps| ps.iter().any(|t| self.occurs(id, t))),
            Ty::Concrete(_) | Ty::Range(_, None) => false,
        }
    }

    /// Adds/merges a tag arm into an open variant row variable, unifying conflicting payloads.
    pub(crate) fn add_open_variant_arm(
        &mut self,
        open_id: u32,
        tag: String,
        payload: Vec<Ty>,
    ) -> Result<(), ()> {
        let root = self.find_variant_row(open_id);
        let existing = match self.variant_rows.get(&root) {
            Some(VariantRowState::Open { arms } | VariantRowState::Closed(arms)) => {
                arms.get(&tag).cloned()
            }
            _ => None,
        };
        let is_closed = matches!(self.variant_rows.get(&root), Some(VariantRowState::Closed(_)));
        match existing {
            Some(prev) => {
                if prev.len() != payload.len() {
                    return Err(());
                }
                let mut unified = Vec::with_capacity(prev.len());
                for (a, b) in prev.iter().zip(payload.iter()) {
                    unified.push(self.unify_exact(a, b)?);
                }
                if let Some(VariantRowState::Open { arms } | VariantRowState::Closed(arms)) =
                    self.variant_rows.get_mut(&root)
                {
                    arms.insert(tag, unified);
                }
                Ok(())
            }
            None => {
                if is_closed {
                    return Err(());
                }
                match self.variant_rows.get_mut(&root) {
                    Some(VariantRowState::Open { arms }) => {
                        arms.insert(tag, payload);
                    }
                    _ => {
                        let mut m = BTreeMap::new();
                        m.insert(tag, payload);
                        self.variant_rows.insert(root, VariantRowState::Open { arms: m });
                    }
                }
                Ok(())
            }
        }
    }

    /// Core structural HM exact unification (non-nominal-row cases; nominal-to-row matching
    /// is handled by `TypeChecker::unify_types` which has access to `nominal_defs`).
    pub(crate) fn unify_exact(&mut self, a: &Ty, b: &Ty) -> Result<Ty, ()> {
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
            (Ty::DynArray(ia), Ty::DynArray(ib)) => {
                Ok(Ty::DynArray(Box::new(self.unify_exact(&ia, &ib)?)))
            }
            (Ty::Handle(a, ka, va), Ty::Handle(b, kb, vb)) if a == b => {
                let k = self.unify_exact(&ka, &kb)?;
                let v = self.unify_exact(&va, &vb)?;
                Ok(Ty::Handle(a, Box::new(k), Box::new(v)))
            }
            (Ty::Weak(ia), Ty::Weak(ib)) => Ok(Ty::Weak(Box::new(self.unify_exact(&ia, &ib)?))),
            (Ty::RawVal(ia), Ty::RawVal(ib)) => {
                Ok(Ty::RawVal(Box::new(self.unify_exact(&ia, &ib)?)))
            }
            (Ty::Nullable(ia), Ty::Nullable(ib)) => Ok(Ty::nullable(self.unify_exact(&ia, &ib)?)),
            (Ty::Nullable(ia), Ty::Concrete(HirType::Nullable(ib)))
            | (Ty::Concrete(HirType::Nullable(ib)), Ty::Nullable(ia)) => {
                Ok(Ty::nullable(self.unify_exact(&ia, &Ty::Concrete(*ib))?))
            }
            (Ty::Range(ka, ea), Ty::Range(kb, eb)) if ka == kb => match (ea, eb) {
                (None, None) => Ok(Ty::Range(ka, None)),
                (Some(ta), Some(tb)) => {
                    Ok(Ty::Range(ka, Some(Box::new(self.unify_exact(&ta, &tb)?))))
                }
                _ => Err(()),
            },
            (Ty::CheckedOverflow(ia), Ty::CheckedOverflow(ib)) => {
                let inner = self.unify_exact(&ia, &ib)?;
                Ok(Ty::CheckedOverflow(Box::new(inner)))
            }
            (Ty::Tuple(ea), Ty::Tuple(eb)) if ea.len() == eb.len() => {
                let mut res = Vec::with_capacity(ea.len());
                for (x, y) in ea.iter().zip(eb.iter()) {
                    res.push(self.unify_exact(x, y)?);
                }
                Ok(Ty::Tuple(res))
            }
            (Ty::Array(ea, la), Ty::Array(eb, lb)) => {
                let l = self.unify_const_dim(&la, &lb)?;
                Ok(Ty::Array(Box::new(self.unify_exact(&ea, &eb)?), l))
            }
            (
                Ty::Nominal {
                    def_id: da,
                    args: aa,
                    const_args: ca,
                },
                Ty::Nominal {
                    def_id: db,
                    args: ab,
                    const_args: cb,
                },
            ) if da == db && aa.len() == ab.len() && ca.len() == cb.len() => {
                let mut res = Vec::with_capacity(aa.len());
                for (x, y) in aa.iter().zip(ab.iter()) {
                    res.push(self.unify_exact(x, y)?);
                }
                let mut cres = Vec::with_capacity(ca.len());
                for (x, y) in ca.iter().zip(cb.iter()) {
                    cres.push(self.unify_const_dim(x, y)?);
                }
                Ok(Ty::Nominal {
                    def_id: da,
                    args: res,
                    const_args: cres,
                })
            }
            (
                Ty::Fn {
                    inout: mpa,
                    params: pa,
                    ret: ra,
                    effect: ea,
                },
                Ty::Fn {
                    inout: mpb,
                    params: pb,
                    ret: rb,
                    effect: eb,
                },
            ) if mpa == mpb && pa.len() == pb.len() => {
                let mut params = Vec::with_capacity(pa.len());
                for (x, y) in pa.iter().zip(pb.iter()) {
                    params.push(self.unify_exact(x, y)?);
                }
                let ret = self.unify_exact(&ra, &rb)?;
                let eff = self.unify_effect_rows(ea, eb)?;
                Ok(Ty::Fn {
                    inout: mpa,
                    params,
                    ret: Box::new(ret),
                    effect: eff,
                })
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
                        if pa.len() != pb.len() {
                            return Err(());
                        }
                        let mut ups = Vec::with_capacity(pa.len());
                        for (ta, tb) in pa.iter().zip(pb.iter()) {
                            ups.push(self.unify_exact(ta, tb)?);
                        }
                        merged.insert(tag.clone(), ups);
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
                let final_open = match (oa, ob) {
                    (Some(id_a), Some(id_b)) => {
                        let ra = self.find_variant_row(id_a);
                        let rb = self.find_variant_row(id_b);
                        self.variant_rows.insert(
                            ra,
                            VariantRowState::Open {
                                arms: merged.clone(),
                            },
                        );
                        if rb != ra {
                            self.variant_rows.insert(rb, VariantRowState::Link(ra));
                        }
                        Some(ra)
                    }
                    (Some(id_a), None) => {
                        let ra = self.find_variant_row(id_a);
                        self.variant_rows
                            .insert(ra, VariantRowState::Closed(merged.clone()));
                        None
                    }
                    (None, Some(id_b)) => {
                        let rb = self.find_variant_row(id_b);
                        self.variant_rows
                            .insert(rb, VariantRowState::Closed(merged.clone()));
                        None
                    }
                    (None, None) => None,
                };
                Ok(Ty::Variant {
                    arms: merged,
                    open_var: final_open,
                })
            }
            (
                Ty::Record {
                    fields: fa,
                    tail: ta,
                },
                Ty::Record {
                    fields: fb,
                    tail: tb,
                },
            ) => self.unify_records(fa, ta, fb, tb).map_err(|_| ()),
            _ => Err(()),
        }
    }

    /// Rémy-style record row unification enforcing lacks constraints (`r \ {f}`) and optional fields (`f?: T`).
    pub(crate) fn unify_records(
        &mut self,
        fa: BTreeMap<String, RecordFieldTy>,
        ta: Option<u32>,
        fb: BTreeMap<String, RecordFieldTy>,
        tb: Option<u32>,
    ) -> Result<Ty, RowUnifyErr> {
        let ra = ta.map(|id| self.find_record_row(id));
        let rb = tb.map(|id| self.find_record_row(id));
        let lacks_a = ra.map(|id| self.record_row_lacks(id)).unwrap_or_default();
        let lacks_b = rb.map(|id| self.record_row_lacks(id)).unwrap_or_default();

        let mut common: BTreeMap<String, RecordFieldTy> = BTreeMap::new();
        let mut only_a: BTreeMap<String, RecordFieldTy> = BTreeMap::new();
        let mut only_b: BTreeMap<String, RecordFieldTy> = BTreeMap::new();

        for (k, va) in &fa {
            if let Some(vb) = fb.get(k) {
                let unified = self.unify_record_field(va, vb).map_err(|_| RowUnifyErr::FieldType(k.clone()))?;
                common.insert(k.clone(), unified);
            } else {
                only_a.insert(k.clone(), va.clone());
            }
        }
        for (k, vb) in &fb {
            if !fa.contains_key(k) {
                only_b.insert(k.clone(), vb.clone());
            }
        }

        // Check `only_a` against `b`'s tail and lacks constraints.
        let mut extra_for_b: BTreeMap<String, RecordFieldTy> = BTreeMap::new();
        for (k, va) in only_a {
            if let Some(_rb_id) = rb {
                if lacks_b.contains(&k) {
                    return Err(RowUnifyErr::LacksViolation(k));
                }
                if !va.optional {
                    extra_for_b.insert(k.clone(), va.clone());
                    common.insert(k, va);
                } else {
                    common.insert(k, va);
                }
            } else if va.optional {
                // Closed record `b` omits optional field `k` -> allowed (`null`)!
                common.insert(k, va);
            } else {
                return Err(RowUnifyErr::MissingField(k));
            }
        }

        // Check `only_b` against `a`'s tail and lacks constraints.
        let mut extra_for_a: BTreeMap<String, RecordFieldTy> = BTreeMap::new();
        for (k, vb) in only_b {
            if let Some(_ra_id) = ra {
                if lacks_a.contains(&k) {
                    return Err(RowUnifyErr::LacksViolation(k));
                }
                if !vb.optional {
                    extra_for_a.insert(k.clone(), vb.clone());
                    common.insert(k, vb);
                } else {
                    common.insert(k, vb);
                }
            } else if vb.optional {
                // Closed record `a` omits optional field `k` -> allowed (`null`)!
                common.insert(k, vb);
            } else {
                return Err(RowUnifyErr::MissingField(k));
            }
        }

        let final_tail = match (ra, rb) {
            (None, None) => None,
            (Some(a_id), None) => {
                // `b` is a closed concrete record: record its exact concrete fields on `a_id`
                // so optional fields present/absent in `b` specialize distinctly in Stage 3!
                let mut concrete_b = BTreeMap::new();
                for (k, vb) in &fb {
                    let eff_ty = common
                        .get(k)
                        .map(|c| {
                            if !vb.optional && !matches!(self.resolve(&vb.ty), Ty::Nullable(_) | Ty::Concrete(HirType::Nullable(_))) {
                                self.resolve(&vb.ty)
                            } else {
                                c.ty.clone()
                            }
                        })
                        .unwrap_or_else(|| self.resolve(&vb.ty));
                    concrete_b.insert(
                        k.clone(),
                        RecordFieldTy {
                            ty: eff_ty,
                            optional: vb.optional,
                        },
                    );
                }
                self.record_rows.insert(
                    a_id,
                    RecordRowState::Bound {
                        fields: concrete_b,
                        tail: None,
                    },
                );
                None
            }
            (None, Some(b_id)) => {
                let mut concrete_a = BTreeMap::new();
                for (k, va) in &fa {
                    let eff_ty = common
                        .get(k)
                        .map(|c| {
                            if !va.optional && !matches!(self.resolve(&va.ty), Ty::Nullable(_) | Ty::Concrete(HirType::Nullable(_))) {
                                self.resolve(&va.ty)
                            } else {
                                c.ty.clone()
                            }
                        })
                        .unwrap_or_else(|| self.resolve(&va.ty));
                    concrete_a.insert(
                        k.clone(),
                        RecordFieldTy {
                            ty: eff_ty,
                            optional: va.optional,
                        },
                    );
                }
                self.record_rows.insert(
                    b_id,
                    RecordRowState::Bound {
                        fields: concrete_a,
                        tail: None,
                    },
                );
                None
            }
            (Some(a_id), Some(b_id)) => {
                if a_id == b_id {
                    if !extra_for_a.is_empty() || !extra_for_b.is_empty() {
                        return Err(RowUnifyErr::InfiniteRow);
                    }
                    Some(a_id)
                } else {
                    let mut combined_lacks = lacks_a;
                    combined_lacks.extend(lacks_b);
                    combined_lacks.extend(extra_for_a.keys().cloned());
                    combined_lacks.extend(extra_for_b.keys().cloned());
                    if extra_for_a.is_empty() && extra_for_b.is_empty() {
                        self.record_rows.insert(
                            a_id,
                            RecordRowState::Open {
                                lacks: combined_lacks,
                            },
                        );
                        self.record_rows.insert(b_id, RecordRowState::Link(a_id));
                        Some(a_id)
                    } else {
                        let fresh = self.fresh_record_row(combined_lacks);
                        self.record_rows.insert(
                            a_id,
                            RecordRowState::Bound {
                                fields: extra_for_a,
                                tail: Some(fresh),
                            },
                        );
                        self.record_rows.insert(
                            b_id,
                            RecordRowState::Bound {
                                fields: extra_for_b,
                                tail: Some(fresh),
                            },
                        );
                        Some(fresh)
                    }
                }
            }
        };

        Ok(Ty::Record {
            fields: common,
            tail: final_tail,
        })
    }

    fn unify_record_field(&mut self, a: &RecordFieldTy, b: &RecordFieldTy) -> Result<RecordFieldTy, ()> {
        let ta = self.resolve(&a.ty);
        let tb = self.resolve(&b.ty);
        match (a.optional, b.optional) {
            (false, false) => {
                let u = self.unify_exact(&ta, &tb)?;
                Ok(RecordFieldTy {
                    ty: u,
                    optional: false,
                })
            }
            (true, true) => {
                let u = self.unify_exact(&ta, &tb)?;
                Ok(RecordFieldTy {
                    ty: Ty::nullable(u),
                    optional: true,
                })
            }
            (true, false) => {
                // `a` is optional (`T?`), `b` is required (`U` or `U?`):
                // allow `b` to supply `T?` OR non-null `T`! Reject conflicting types like `Str` vs `Int?`!
                if let Ok(u) = self.unify_exact(&ta, &tb) {
                    Ok(RecordFieldTy {
                        ty: u,
                        optional: false,
                    })
                } else if let Ty::Nullable(a_inner) = &ta {
                    let u = self.unify_exact(a_inner, &tb)?;
                    Ok(RecordFieldTy {
                        ty: u,
                        optional: false,
                    })
                } else {
                    Err(())
                }
            }
            (false, true) => self.unify_record_field(b, a),
        }
    }

    pub(crate) fn format_ty(&self, ty: &Ty) -> String {
        self.format_ty_with_defs(ty, &[])
    }

    pub(crate) fn format_ty_with_defs(&self, ty: &Ty, defs: &[NominalDef]) -> String {
        match self.resolve(ty) {
            Ty::Concrete(h) => h.to_string(),
            Ty::Var(id) => format!("?T{id}"),
            Ty::IntLit(_) => "{integer}".to_string(),
            Ty::FloatLit(_) => "{float}".to_string(),
            Ty::DynArray(inner) => format!("Array[{}]", self.format_ty_with_defs(&inner, defs)),
            Ty::Handle(HandleKind::Thread, a, b) => format!(
                "Thread[{}, {}]",
                self.format_ty_with_defs(&a, defs),
                self.format_ty_with_defs(&b, defs)
            ),
            Ty::Handle(k, ..) if k.is_exclusive() => format!("{k:?}"),
            Ty::Handle(k, a, _) => format!("{k:?}[{}]", self.format_ty_with_defs(&a, defs)),
            Ty::Weak(inner) => format!("Weak[{}]", self.format_ty_with_defs(&inner, defs)),
            Ty::RawVal(inner) => format!("RawVal[{}]", self.format_ty_with_defs(&inner, defs)),
            Ty::Nullable(inner) => format!("{}?", self.format_ty_with_defs(&inner, defs)),
            Ty::Range(kind, None) => kind.to_string(),
            Ty::Range(kind, Some(e)) => {
                format!("{kind}[{}]", self.format_ty_with_defs(&e, defs))
            }
            Ty::CheckedOverflow(inner) => {
                format!("[#Ok({}) | #Overflow]", self.format_ty_with_defs(&inner, defs))
            }
            Ty::Tuple(elems) => {
                let ps: Vec<String> = elems
                    .iter()
                    .map(|e| self.format_ty_with_defs(e, defs))
                    .collect();
                if ps.len() == 1 {
                    format!("({},)", ps[0])
                } else {
                    format!("({})", ps.join(", "))
                }
            }
            Ty::Array(elem, len) => {
                format!("[{}; {len}]", self.format_ty_with_defs(&elem, defs))
            }
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => {
                let name = defs
                    .get(def_id.0 as usize)
                    .map(|d| d.name.as_str())
                    .unwrap_or("Nominal");
                if args.is_empty() && const_args.is_empty() {
                    name.to_string()
                } else {
                    let mut as_s: Vec<String> = args
                        .iter()
                        .map(|a| self.format_ty_with_defs(a, defs))
                        .collect();
                    for c in &const_args {
                        as_s.push(c.to_string());
                    }
                    format!("{name}[{}]", as_s.join(", "))
                }
            }
            Ty::Fn {
                inout,
                params,
                ret,
                effect,
            } => {
                let (effs, is_open) = self.effect_row_info(effect);
                let eff_prefix = if !is_open && effs.is_empty() {
                    String::new()
                } else if effs.is_empty() {
                    "effect ".to_string()
                } else {
                    let tags: Vec<&str> = effs.iter().map(|e| e.as_str()).collect();
                    format!("effect<{}> ", tags.join(", "))
                };
                let ps: Vec<String> = params
                    .iter()
                    .map(|p| self.format_ty_with_defs(p, defs))
                    .collect();
                format!(
                    "{eff_prefix}fn({}{}) -> {}",
                    if inout { "mut " } else { "" },
                    ps.join(", "),
                    self.format_ty_with_defs(&ret, defs)
                )
            }
            Ty::Record { fields, tail } => {
                let mut parts: Vec<String> = fields
                    .iter()
                    .map(|(k, rf)| {
                        if rf.optional {
                            format!("{k}?: {}", self.format_ty_with_defs(&rf.ty, defs))
                        } else {
                            format!("{k}: {}", self.format_ty_with_defs(&rf.ty, defs))
                        }
                    })
                    .collect();
                if let Some(rid) = tail {
                    let lacks = self.record_row_lacks(rid);
                    if lacks.is_empty() {
                        parts.push("..r".to_string());
                    } else {
                        let ls: Vec<&str> = lacks.iter().map(|s| s.as_str()).collect();
                        parts.push(format!("..r\\{{{}}}", ls.join(",")));
                    }
                }
                format!("{{ {} }}", parts.join(", "))
            }
            Ty::Variant { arms, open_var } => {
                let mut parts: Vec<String> = arms
                    .iter()
                    .map(|(tag, ps)| {
                        if ps.is_empty() {
                            format!("#{tag}")
                        } else {
                            let s: Vec<String> = ps
                                .iter()
                                .map(|t| self.format_ty_with_defs(t, defs))
                                .collect();
                            format!("#{tag}({})", s.join(", "))
                        }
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

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) enum RowUnifyErr {
    MissingField(String),
    LacksViolation(String),
    FieldType(String),
    InfiniteRow,
}

// =============================================================================
// Intermediate Typed AST (pre-monomorphization)
// =============================================================================

#[derive(Debug, Clone)]
pub(crate) struct TypedBlock {
    pub stmts: Vec<TypedStmt>,
    pub tail: Option<Box<TypedExpr>>,
    pub ty: Ty,
    pub span: Span,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) enum TypedFieldStep {
    Field {
        name: String,
        span: Span,
    },
    TupleIndex {
        index: usize,
        span: Span,
    },
    Index {
        index: Box<TypedExpr>,
        index_expected: Ty,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct TypedPattern {
    pub kind: TypedPatternKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub(crate) enum TypedPatternKind {
    Wildcard,
    Binding {
        id: LocalId,
        name: String,
        is_mut: bool,
        narrow_to: Option<Ty>,
    },
    IntLit {
        neg: bool,
        val: u128,
    },
    FloatLit(f64),
    BoolLit(bool),
    CharLit(char),
    StrLit(String),
    NullLit,
    UnitLit,
    Some(Box<TypedPattern>),
    Tag {
        tag: String,
        args: Vec<TypedPattern>,
    },
    NominalWrap(Box<TypedPattern>),
    Record {
        fields: Vec<(String, TypedPattern)>,
    },
    Tuple(Vec<TypedPattern>),
    Array {
        elems: Vec<TypedPattern>,
        rest: Option<(LocalId, String, Ty)>,
    },
    Or(Vec<TypedPattern>),
}

#[derive(Debug, Clone)]
pub(crate) struct TypedMatchArm {
    pub pattern: TypedPattern,
    pub guard: Option<TypedExpr>,
    pub body: TypedExpr,
}

#[derive(Debug, Clone)]
pub(crate) enum TypedStmt {
    Let {
        id: LocalId,
        name: String,
        is_mut: bool,
        ty: Ty,
        value: TypedExpr,
        span: Span,
    },
    LetPat {
        pattern: TypedPattern,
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
    FieldAssign {
        target_id: LocalId,
        target_name: String,
        target_ty: Ty,
        path: Vec<TypedFieldStep>,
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
    WhileLet {
        pattern: TypedPattern,
        scrutinee: TypedExpr,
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
pub(crate) struct TypedCallArg {
    pub expr: TypedExpr,
    pub param_ty: Ty,
    pub mut_local: Option<LocalId>,
}

/// Recorded scheme instantiation at a polymorphic call site, consumed by Stage 3 Monomorphizer.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct CallInst {
    pub type_vars: Vec<(u32, Ty)>,
    pub const_vars: Vec<(u32, ConstDim)>,
    pub record_rows: Vec<(u32, u32)>,
    pub variant_rows: Vec<(u32, u32)>,
    pub effect_rows: Vec<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub(crate) struct TypedExpr {
    pub kind: TypedExprKind,
    pub ty: Ty,
    pub span: Span,
}

/// Static operands survive inference until all generic and row variables are known.
/// Function identifiers are resolved in the declaring module, never the caller.
#[derive(Debug, Clone)]
pub(crate) enum Reflection {
    Kind,
    Arity,
    FieldCount,
    FieldNames,
    TagNames,
    Field(String),
    Dispatch(BTreeMap<String, String>),
    Map {
        tuple: bool,
        fallible: bool,
        visitor: String,
    },
    Build {
        tuple: bool,
        fallible: bool,
        visitor: String,
    },
    Fold {
        seed: Box<TypedExpr>,
        visitor: String,
        fallible: bool,
    },
    VisitVariant(String),
    BuildVariant {
        fallible: bool,
        tag: Box<TypedExpr>,
        visitor: String,
        unknown: String,
    },
    VisitInner(String),
    BuildInner(String, bool),
}

#[derive(Debug, Clone)]
pub(crate) enum TypedExprKind {
    Reflect {
        op: Reflection,
        target: Ty,
        input: Option<Box<TypedExpr>>,
    },
    BoxDyn(Box<TypedExpr>),
    DynCall {
        mut_local: Option<LocalId>,
        receiver: Box<TypedExpr>,
        slot: usize,
        args: Vec<(TypedExpr, Ty)>,
    },
    Meta {
        target: Ty,
        value: Option<Box<TypedExpr>>,
    },
    Dispatch {
        interface: String,
        params: Vec<Ty>,
        method: String,
        args: Vec<TypedCallArg>,
    },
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
    UnwrapNullable(Box<TypedExpr>),
    OptChain {
        scrutinee: Box<TypedExpr>,
        binding: (LocalId, String, Ty),
        some_expr: Box<TypedExpr>,
    },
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
        payloads: Vec<TypedExpr>,
    },
    MakeRecord {
        fields: Vec<(String, TypedExpr)>,
    },
    RecordUpdate {
        base: Box<TypedExpr>,
        updates: Vec<(String, TypedExpr)>,
    },
    MakeTuple(Vec<TypedExpr>),
    TupleIndex {
        receiver: Box<TypedExpr>,
        index: usize,
    },
    MakeArray {
        elems: Vec<TypedExpr>,
        elem_ty: Ty,
    },
    MakeArrayRepeat {
        elem: Box<TypedExpr>,
        elem_ty: Ty,
        count: ConstDim,
    },
    /// Compile-time `const N: usize` generic parameter evaluated to `usize` in Stage 3.
    ConstParam(ConstDim),
    /// Reference to an immortal `.rodata` `const` entry (`header == 0`).
    ConstRef {
        const_id: usize,
    },
    /// Constructs a closure value capturing outer values by immutable CoW snapshot.
    MakeClosure {
        fn_id: FnId,
        captures: Vec<TypedExpr>,
    },
    /// First-class named function value (lowered to an adapter thunk + `.rodata` name meta).
    FnValue {
        target_fn: FnId,
        call_inst: Option<CallInst>,
        display_name: String,
    },
    /// Loads captured value at `index` inside a closure body.
    LoadCapture {
        index: usize,
    },
    /// Indirect call through a first-class function / closure value.
    CallIndirect {
        mut_local: Option<LocalId>,
        callee: Box<TypedExpr>,
        args: Vec<(TypedExpr, Ty)>,
    },
    /// Higher-order `.map(f)` on `[T; N]`, `Array[T]`, or bounded `Range[T]`.
    CollectionMap {
        receiver: Box<TypedExpr>,
        func: Box<TypedExpr>,
    },
    /// Higher-order `.filter(f)` on `[T; N]`, `Array[T]`, or bounded `Range[T]`.
    CollectionFilter {
        receiver: Box<TypedExpr>,
        func: Box<TypedExpr>,
    },
    /// Higher-order `.fold(init, f)` on `[T; N]`, `Array[T]`, or bounded `Range[T]`.
    CollectionFold {
        receiver: Box<TypedExpr>,
        init: Box<TypedExpr>,
        func: Box<TypedExpr>,
    },
    WrapNominal {
        inner: Box<TypedExpr>,
        inner_expected: Ty,
    },
    UnwrapNominal(Box<TypedExpr>),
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
        place: Option<Box<TypedExpr>>,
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
        call_inst: Option<CallInst>,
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
    Match {
        scrutinee: Box<TypedExpr>,
        arms: Vec<TypedMatchArm>,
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

/// Generalized HM scheme for a polymorphic or row-polymorphic function.
#[derive(Debug, Clone, Default)]
pub(crate) struct FnScheme {
    pub type_vars: Vec<u32>,
    pub const_vars: Vec<u32>,
    /// `(row_var_id, lacks_fields)`
    pub record_rows: Vec<(u32, BTreeSet<String>)>,
    /// `(vrow_id, optional (parent_vrow_id, excluded_tags))`
    pub variant_rows: Vec<(u32, Option<(u32, BTreeSet<String>)>)>,
    /// Open effect row variables (for higher-order effect polymorphism).
    pub effect_rows: Vec<u32>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct FnSig {
    pub id: FnId,
    pub module_id: ModuleId,
    pub name: String,
    pub display_name: String,
    pub assoc_type: Option<NominalDefId>,
    pub is_pub: bool,
    pub is_closure: bool,
    pub capture_tys: Vec<Ty>,
    pub is_effectful: bool,
    pub effect_ceiling: Option<EffectSet>,
    /// Effect row variables appearing in callback parameters (enabling pure calls when passed pure closures).
    pub effect_param_vars: Vec<u32>,
    pub explicit_params: Vec<GenericParamSpec>,
    pub params: Vec<(LocalId, String, bool, Ty)>,
    pub ret_ty: Ty,
    pub is_polymorphic: bool,
    pub scheme: FnScheme,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub(crate) enum ResolvedImport {
    Interface,
    Nominal(NominalDefId),
    Alias(ModuleId, String),
    Const(ModuleId, String),
    Fns(Vec<FnId>),
    Module(ModuleId),
}

#[derive(Debug, Clone)]
pub(crate) enum CaptureSource {
    /// Captured directly from an outer local variable in the immediately enclosing frame.
    OuterLocal(LocalId, String),
    /// Chained capture from an outer closure's capture slot `index`.
    OuterCapture(usize),
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct ClosureCapture {
    pub source: CaptureSource,
    pub origin_local: LocalId,
    pub name: String,
    pub ty: Ty,
    pub outer_is_mut: bool,
}

#[allow(dead_code)]
pub(crate) struct ClosureFrame {
    pub scope_floor: usize,
    pub loop_floor: usize,
    pub is_effectful: bool,
    pub effect_ceiling: Option<EffectSet>,
    pub effect_row_id: u32,
    pub ret_ty: Ty,
    pub captures: Vec<ClosureCapture>,
    pub capture_by_origin: HashMap<(usize, LocalId), usize>,
    pub direct_effects: EffectSet,
    pub called_fns: Vec<(FnId, Span)>,
    pub prev_next_local_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConstEvalState {
    InProgress,
    Done,
}

/// Shape hint carried across retry passes for mailbox-constrained collections.
#[derive(Debug, Clone, Copy)]
enum CollectionHint {
    FixedArray(usize),
    DynArray,
    Nominal(NominalDefId),
}

/// Built-in iterators over arrays, UTF-8 strings and ranges.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct BuiltinIterDefs {
    pub array_iter: NominalDefId,
    pub dyn_array_iter: NominalDefId,
    pub str_iter: NominalDefId,
    pub char_indices: NominalDefId,
    pub range_iter: NominalDefId,
}

#[derive(Clone)]
pub(crate) struct LocalBinding {
    pub id: LocalId,
    pub name: String,
    pub is_mut: bool,
    pub ty: Ty,
}

pub(crate) struct LoopContext {
    pub break_ty: Option<Ty>,
    pub saw_break: bool,
}

struct ShadowWarningCandidate {
    outer_id: LocalId,
    name: String,
    shadow_span: Span,
    inner_scope_depth: usize,
}

/// Active type/const/row/effect parameter scope while resolving a `type`, `alias`, or `fn` signature.
#[derive(Default, Clone)]
struct TypeParamScope {
    type_vars: HashMap<String, u32>,
    const_vars: HashMap<String, u32>,
    record_rows: HashMap<String, u32>,
    variant_rows: HashMap<String, u32>,
    effect_rows: HashMap<String, u32>,
}

pub(crate) struct TypeChecker<'a> {
    audit_receivers: Option<&'a mut BTreeMap<usize, &'static str>>,
    editor_types: Option<Vec<(Span, Ty)>>,
    interfaces: interfaces::Registry,
    sources: Vec<&'a ast::Program>,
    metadata: HashMap<meta::Descriptor, usize>,
    reflection_modules: HashSet<ModuleId>,
    pub subst: TypeSubst,
    pub diags: &'a mut DiagnosticBag,
    pub module_names: Vec<String>,
    pub cur_module_id: ModuleId,
    pub root_module_id: ModuleId,

    // Per-module symbol & export tables
    mod_by_name: HashMap<String, ModuleId>,
    /// Per-module `use` namespaces (`short_name -> full_path`).
    imported_modules: Vec<HashMap<String, Vec<String>>>,
    /// Per-module imported non-function items (`local_name -> ResolvedImport`).
    imported_items: Vec<HashMap<String, ResolvedImport>>,
    /// Per-module merged UFCS / free-function overload imports (`local_name -> Vec<FnId>`).
    imported_fns: Vec<HashMap<String, Vec<FnId>>>,
    /// Per-module public exports (direct `pub` items + transitive `pub use` re-exports).
    module_exports: Vec<HashMap<String, ResolvedImport>>,

    pub nominal_defs: Vec<NominalDef>,
    nominal_by_mod_name: HashMap<(ModuleId, String), NominalDefId>,
    aliases_by_mod_name: HashMap<(ModuleId, String), AliasEntry>,
    alias_expanding: Vec<(ModuleId, String)>,
    consts_by_mod_name: HashMap<(ModuleId, String), ConstEntry>,
    const_asts_by_mod_name: HashMap<(ModuleId, String), ast::ConstDecl>,
    const_eval_state: HashMap<(ModuleId, String), ConstEvalState>,
    /// Immortal `.rodata` constants emitted into `HirProgram.rodata_consts` (`(name, ty, val)`).
    pub rodata_consts: Vec<(String, Ty, HirConstVal)>,

    pub fn_sigs: Vec<FnSig>,
    /// Free functions per `(ModuleId, name)` supporting UFCS overloading on distinct receivers.
    fn_by_mod_name: HashMap<(ModuleId, String), Vec<FnId>>,
    /// Flat associated functions (`fn Type.func`) scoped to `Type`'s `NominalDefId`.
    assoc_fns: HashMap<(NominalDefId, String), FnId>,
    /// Lifted closure bodies appended during Pass 2 (`(FnId, TypedBlock)`).
    lifted_closures: Vec<(FnId, TypedBlock)>,
    /// Built-in nominal iterator types.
    pub builtin_iters: Option<BuiltinIterDefs>,

    /// Variant row vars explicitly written in annotations (`[ #A | ..r ]`), which must stay open.
    pub explicit_open_variant_rows: HashSet<u32>,
    mailbox_defaults: Vec<(Ty, Ty)>,
    collection_hints: HashMap<Span, CollectionHint>,
    pending_collections: Vec<(Span, Ty)>,
    /// Tag typo safety tracking (`LANGUAGE.md §3.3`).
    pub constructed_tags: Vec<(String, Span)>,
    pub matched_tags: HashSet<String>,

    /// Per-function direct effects & outgoing calls for inter-procedural effect inference.
    direct_effects: Vec<EffectSet>,
    call_graph: Vec<Vec<(FnId, Span)>>,
    expect_exit_thunks: Vec<(TypedBlock, Span)>,

    // Per-function checking state
    cur_fn_idx: usize,
    cur_ret_ty: Ty,
    next_local_id: u32,
    pub scopes: Vec<HashMap<String, LocalBinding>>,
    pub loops: Vec<LoopContext>,
    pub closure_frames: Vec<ClosureFrame>,
    pub smart_casts: SmartCastState,
    /// When true (inside `p == null` / `p != null` comparison), suppress smart-cast unwrapping.
    suppress_smart_cast: bool,
    type_param_scope: TypeParamScope,
    shadow_candidates: Vec<ShadowWarningCandidate>,
    outer_mut_used_after_shadow: HashSet<LocalId>,
}

/// Runs Stage 2 HM type & effect inference + Stage 3 Monomorphization on a single `.bf` file.
pub fn check_program(program: &ast::Program, diags: &mut DiagnosticBag) -> HirProgram {
    check_modules(
        &[ModuleInput {
            name: "main".to_string(),
            program,
        }],
        diags,
    )
}

/// Runs Stage 2 HM type & effect inference + Stage 3 Monomorphization across multiple modules
/// (enforcing `pub` and `opaque type` module boundaries).
pub fn check_modules(modules: &[ModuleInput<'_>], diags: &mut DiagnosticBag) -> HirProgram {
    check_inputs(modules, diags, None, None)
}

/// Types at source sites in the last (editor) module. Resolve after inference so
/// later constraints, including generic calls and mailbox sends, are reflected.
pub struct EditorType {
    pub span: Span,
    pub name: String,
    pub fields: Vec<(String, String)>,
}

pub fn analyze_modules(modules: &[ModuleInput<'_>], diags: &mut DiagnosticBag) -> Vec<EditorType> {
    let mut types = Vec::new();
    check_inputs(modules, diags, None, Some(&mut types));
    types
}

/// Resolve ambiguous member names before dead code removal. In particular,
/// socket.recv and inbox.recv carry different effects. Unresolved modules
/// leave gaps for the whole-bundle source pass to fill conservatively.
pub fn audit_receivers(program: &ast::Program) -> BTreeMap<usize, &'static str> {
    let mut receivers = BTreeMap::new();
    let mut diags = DiagnosticBag::new();
    check_inputs(
        &[ModuleInput {
            name: "main".into(),
            program,
        }],
        &mut diags,
        Some(&mut receivers),
        None,
    );
    receivers
}

fn check_inputs(
    modules: &[ModuleInput<'_>],
    diags: &mut DiagnosticBag,
    audit_receivers: Option<&mut BTreeMap<usize, &'static str>>,
    mut editor: Option<&mut Vec<EditorType>>,
) -> HirProgram {
    // A worker can use a collection before a later send constrains its
    // mailbox. Retry failed dispatch once, carrying only the collection
    // shape across passes. Fresh element variables must still unify with
    // the sender and callback, and no speculative diagnostics escape.
    let mut trial = diags.clone();
    let mut receivers = audit_receivers;
    let (program, hints) = check_pass(
        modules,
        &mut trial,
        receivers.as_deref_mut(),
        editor.as_deref_mut(),
        HashMap::new(),
    );
    if !trial.has_errors() || hints.is_empty() {
        *diags = trial;
        return program;
    }
    if let Some(map) = receivers.as_deref_mut() {
        map.clear()
    }
    check_pass(modules, diags, receivers, editor, hints).0
}

fn check_pass(
    modules: &[ModuleInput<'_>],
    diags: &mut DiagnosticBag,
    audit_receivers: Option<&mut BTreeMap<usize, &'static str>>,
    editor: Option<&mut Vec<EditorType>>,
    collection_hints: HashMap<Span, CollectionHint>,
) -> (HirProgram, HashMap<Span, CollectionHint>) {
    let mod_count = modules.len();
    let mut imported_modules = vec![HashMap::new(); mod_count];
    for map in &mut imported_modules {
        map.insert("io".to_string(), vec!["std".to_string(), "io".to_string()]);
        map.insert(
            "testing".to_string(),
            vec!["std".to_string(), "testing".to_string()],
        );
    }
    let module_names: Vec<String> = modules.iter().map(|m| m.name.clone()).collect();
    let mut mod_by_name = HashMap::new();
    for (i, m) in modules.iter().enumerate() {
        mod_by_name.insert(m.name.clone(), ModuleId(i as u32));
    }

    let root_module_id = ModuleId(mod_count.saturating_sub(1) as u32);
    let (interfaces, programs) = interfaces::expand_implementations(modules, diags);
    let inputs: Vec<_> = modules
        .iter()
        .zip(&programs)
        .map(|(m, program)| ModuleInput {
            name: m.name.clone(),
            program,
        })
        .collect();
    let mut checker = TypeChecker {
        collection_hints,
        pending_collections: Vec::new(),
        audit_receivers,
        editor_types: editor.as_ref().map(|_| Vec::new()),
        interfaces,
        sources: modules.iter().map(|m| m.program).collect(),
        metadata: HashMap::new(),
        reflection_modules: HashSet::new(),
        subst: TypeSubst::default(),
        diags,
        module_names,
        cur_module_id: ModuleId(0),
        root_module_id,
        mod_by_name,
        imported_modules,
        imported_items: vec![HashMap::new(); mod_count],
        imported_fns: vec![HashMap::new(); mod_count],
        module_exports: vec![HashMap::new(); mod_count],
        nominal_defs: Vec::new(),
        nominal_by_mod_name: HashMap::new(),
        aliases_by_mod_name: HashMap::new(),
        alias_expanding: Vec::new(),
        consts_by_mod_name: HashMap::new(),
        const_asts_by_mod_name: HashMap::new(),
        const_eval_state: HashMap::new(),
        rodata_consts: Vec::new(),
        fn_sigs: Vec::new(),
        fn_by_mod_name: HashMap::new(),
        assoc_fns: HashMap::new(),
        lifted_closures: Vec::new(),
        builtin_iters: None,
        explicit_open_variant_rows: HashSet::new(),
        mailbox_defaults: Vec::new(),
        constructed_tags: Vec::new(),
        matched_tags: HashSet::new(),
        direct_effects: Vec::new(),
        call_graph: Vec::new(),
        expect_exit_thunks: Vec::new(),
        cur_fn_idx: 0,
        cur_ret_ty: Ty::unit(),
        next_local_id: 0,
        scopes: Vec::new(),
        loops: Vec::new(),
        closure_frames: Vec::new(),
        smart_casts: SmartCastState::default(),
        suppress_smart_cast: false,
        type_param_scope: TypeParamScope::default(),
        shadow_candidates: Vec::new(),
        outer_mut_used_after_shadow: HashSet::new(),
    };
    let program = checker.run_modules(&inputs);
    if let Some(output) = editor {
        output.clear(); // A second inference pass supersedes all speculative sites.
        let display = |ty: &Ty| checker.subst.format_ty_with_defs(ty, &checker.nominal_defs);
        for (span, ty) in checker.editor_types.take().unwrap_or_default() {
            let name = display(&ty);
            if name.starts_with("?T") || name == "{integer}" || name == "{float}" {
                continue;
            }
            // Only structural records expose their fields here. The editor uses
            // declaration visibility and docs for nominal and opaque types.
            let fields = match checker.subst.resolve(&ty) {
                Ty::Record { fields, .. } => fields
                    .into_iter()
                    .map(|(key, field)| (key, display(&field.ty)))
                    .collect(),
                _ => Vec::new(),
            };
            output.push(EditorType { span, name, fields });
        }
    }
    let mut hints = HashMap::new();
    for (site, ty) in &checker.pending_collections {
        match checker.subst.resolve(ty) {
            Ty::Array(_, ConstDim::Concrete(n)) => {
                hints.insert(*site, CollectionHint::FixedArray(n));
            }
            Ty::DynArray(_) => {
                hints.insert(*site, CollectionHint::DynArray);
            }
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } if args.len() == 1 && const_args.is_empty() => {
                hints.insert(*site, CollectionHint::Nominal(def_id));
            }
            _ => {}
        }
    }
    (program, hints)
}

impl<'a> TypeChecker<'a> {
    fn seed_builtin_iter_defs(&mut self) {
        let mod0 = ModuleId(0);
        // 1. `ArrayIter[T, const N: usize] = { data: [T; N], idx: usize }`
        let t_arr = self.subst.fresh_var_id();
        let n_arr = self.subst.fresh_var_id();
        let array_iter = NominalDefId(self.nominal_defs.len() as u32);
        self.nominal_defs.push(NominalDef {
            id: array_iter,
            module_id: mod0,
            name: "ArrayIter".to_string(),
            is_pub: true,
            is_opaque: false,
            type_params: vec!["T".to_string()],
            type_param_vars: vec![t_arr],
            const_param_vars: vec![n_arr],
            explicit_params: vec![
                GenericParamSpec::Type {
                    name: "T".to_string(),
                    var: t_arr,
                },
                GenericParamSpec::Const {
                    name: "N".to_string(),
                    var: n_arr,
                },
            ],
            body: NominalBodyKind::Record(vec![
                (
                    "data".to_string(),
                    RecordFieldTy {
                        ty: Ty::Array(Box::new(Ty::Var(t_arr)), ConstDim::Var(n_arr)),
                        optional: false,
                    },
                ),
                (
                    "idx".to_string(),
                    RecordFieldTy {
                        ty: Ty::int(IntKind::Usize),
                        optional: false,
                    },
                ),
            ]),
            span: Span::dummy(SourceId(0)),
        });

        // StrIter and CharIndices advance by the decoded scalar width.
        let mut buffer_iter = |name: &str, data_ty: Ty| {
            let id = NominalDefId(self.nominal_defs.len() as u32);
            self.nominal_defs.push(NominalDef {
                id,
                module_id: mod0,
                name: name.to_string(),
                is_pub: true,
                is_opaque: false,
                type_params: Vec::new(),
                type_param_vars: Vec::new(),
                const_param_vars: Vec::new(),
                explicit_params: Vec::new(),
                body: NominalBodyKind::Record(vec![
                    (
                        "data".to_string(),
                        RecordFieldTy {
                            ty: data_ty,
                            optional: false,
                        },
                    ),
                    (
                        "idx".to_string(),
                        RecordFieldTy {
                            ty: Ty::int(IntKind::Usize),
                            optional: false,
                        },
                    ),
                ]),
                span: Span::dummy(SourceId(0)),
            });
            id
        };
        let str_iter = buffer_iter("StrIter", Ty::str());
        let char_indices = buffer_iter("CharIndices", Ty::str());

        // 4. `RangeIter[T] = { cur: T, end: T, inclusive: Bool, exhausted: Bool }`
        let t_rng = self.subst.fresh_var_id();
        let range_iter = NominalDefId(self.nominal_defs.len() as u32);
        self.nominal_defs.push(NominalDef {
            id: range_iter,
            module_id: mod0,
            name: "RangeIter".to_string(),
            is_pub: true,
            is_opaque: false,
            type_params: vec!["T".to_string()],
            type_param_vars: vec![t_rng],
            const_param_vars: Vec::new(),
            explicit_params: vec![GenericParamSpec::Type {
                name: "T".to_string(),
                var: t_rng,
            }],
            body: NominalBodyKind::Record(vec![
                (
                    "cur".to_string(),
                    RecordFieldTy {
                        ty: Ty::Var(t_rng),
                        optional: false,
                    },
                ),
                (
                    "end".to_string(),
                    RecordFieldTy {
                        ty: Ty::Var(t_rng),
                        optional: false,
                    },
                ),
                (
                    "inclusive".to_string(),
                    RecordFieldTy {
                        ty: Ty::bool(),
                        optional: false,
                    },
                ),
                (
                    "exhausted".to_string(),
                    RecordFieldTy {
                        ty: Ty::bool(),
                        optional: false,
                    },
                ),
            ]),
            span: Span::dummy(SourceId(0)),
        });

        // 2b. `DynArrayIter[T] = { data: Array[T], idx: usize }`
        let t_darr = self.subst.fresh_var_id();
        let dyn_array_iter = NominalDefId(self.nominal_defs.len() as u32);
        self.nominal_defs.push(NominalDef {
            id: dyn_array_iter,
            module_id: mod0,
            name: "DynArrayIter".to_string(),
            is_pub: true,
            is_opaque: false,
            type_params: vec!["T".to_string()],
            type_param_vars: vec![t_darr],
            const_param_vars: Vec::new(),
            explicit_params: vec![GenericParamSpec::Type {
                name: "T".to_string(),
                var: t_darr,
            }],
            body: NominalBodyKind::Record(vec![
                (
                    "data".to_string(),
                    RecordFieldTy {
                        ty: Ty::DynArray(Box::new(Ty::Var(t_darr))),
                        optional: false,
                    },
                ),
                (
                    "idx".to_string(),
                    RecordFieldTy {
                        ty: Ty::int(IntKind::Usize),
                        optional: false,
                    },
                ),
            ]),
            span: Span::dummy(SourceId(0)),
        });

        self.builtin_iters = Some(BuiltinIterDefs {
            array_iter,
            dyn_array_iter,
            str_iter,
            char_indices,
            range_iter,
        });
    }

    fn run_modules(&mut self, modules: &[ModuleInput<'_>]) -> HirProgram {
        self.seed_builtin_iter_defs();
        self.interfaces.builtin_count = self.nominal_defs.len();

        // =====================================================================
        // Pass 0: Collect `use`, `alias`, nominal `type` placeholders, `const` ASTs, and `fn` stubs
        // =====================================================================
        let mut use_asts: Vec<(ModuleId, &ast::UseDecl)> = Vec::new();
        let mut type_asts: Vec<(NominalDefId, ModuleId, &ast::TypeDecl)> = Vec::new();
        let mut const_order: Vec<(ModuleId, String)> = Vec::new();
        let mut fn_asts: Vec<(ModuleId, &ast::FnDecl)> = Vec::new();
        let mut pending_assoc_fns: Vec<(ModuleId, FnId, &ast::FnDecl)> = Vec::new();

        for (m_idx, m_in) in modules.iter().enumerate() {
            let mod_id = ModuleId(m_idx as u32);
            self.cur_module_id = mod_id;

            for item in &m_in.program.items {
                match item {
                    ast::Item::Interface(i) => {
                        if i.is_pub {
                            self.module_exports[m_idx]
                                .insert(i.name.node.clone(), ResolvedImport::Interface);
                        }
                    }
                    ast::Item::Impl(_) => {}
                    ast::Item::Use(u) => {
                        use_asts.push((mod_id, u));
                    }
                    ast::Item::Type(td) => {
                        let key = (mod_id, td.name.node.clone());
                        if self.nominal_by_mod_name.contains_key(&key)
                            || self.aliases_by_mod_name.contains_key(&key)
                        {
                            self.diags.error(
                                "E_DUPLICATE_TYPE",
                                format!("duplicate type definition `{}`", td.name.node),
                                td.name.span,
                            );
                            continue;
                        }
                        let def_id = NominalDefId(self.nominal_defs.len() as u32);
                        let mut type_params = Vec::new();
                        let mut type_param_vars = Vec::new();
                        let mut const_param_vars = Vec::new();
                        let mut explicit_params = Vec::new();
                        for tp in &td.type_params {
                            match tp {
                                ast::TypeParam::Type { name, .. } => {
                                    let vid = self.subst.fresh_var_id();
                                    type_params.push(name.node.clone());
                                    type_param_vars.push(vid);
                                    explicit_params.push(GenericParamSpec::Type {
                                        name: name.node.clone(),
                                        var: vid,
                                    });
                                }
                                ast::TypeParam::Const { name, .. } => {
                                    let cid = self.subst.fresh_var_id();
                                    const_param_vars.push(cid);
                                    explicit_params.push(GenericParamSpec::Const {
                                        name: name.node.clone(),
                                        var: cid,
                                    });
                                }
                                ast::TypeParam::Row { name, lacks, .. } => {
                                    let lack_set: BTreeSet<String> =
                                        lacks.iter().map(|s| s.node.clone()).collect();
                                    let rid = self.subst.fresh_record_row(lack_set.clone());
                                    explicit_params.push(GenericParamSpec::Row {
                                        name: name.node.clone(),
                                        var: rid,
                                        lacks: lack_set,
                                    });
                                }
                            }
                        }
                        self.nominal_defs.push(NominalDef {
                            id: def_id,
                            module_id: mod_id,
                            name: td.name.node.clone(),
                            is_pub: td.is_pub,
                            is_opaque: td.is_opaque,
                            type_params,
                            type_param_vars,
                            const_param_vars,
                            explicit_params,
                            body: NominalBodyKind::Newtype(Ty::unit()),
                            span: td.span,
                        });
                        self.nominal_by_mod_name.insert(key, def_id);
                        if td.is_pub {
                            self.module_exports[m_idx]
                                .insert(td.name.node.clone(), ResolvedImport::Nominal(def_id));
                        }
                        type_asts.push((def_id, mod_id, td));
                    }
                    ast::Item::Alias(ad) => {
                        let key = (mod_id, ad.name.node.clone());
                        if self.nominal_by_mod_name.contains_key(&key)
                            || self.aliases_by_mod_name.contains_key(&key)
                        {
                            self.diags.error(
                                "E_DUPLICATE_TYPE",
                                format!("duplicate alias/type definition `{}`", ad.name.node),
                                ad.name.span,
                            );
                            continue;
                        }
                        self.aliases_by_mod_name.insert(
                            key,
                            AliasEntry {
                                module_id: mod_id,
                                is_pub: ad.is_pub,
                                decl: ad.clone(),
                            },
                        );
                        if ad.is_pub {
                            self.module_exports[m_idx].insert(
                                ad.name.node.clone(),
                                ResolvedImport::Alias(mod_id, ad.name.node.clone()),
                            );
                        }
                    }
                    ast::Item::Const(cd) => {
                        let key = (mod_id, cd.name.node.clone());
                        if self.const_asts_by_mod_name.contains_key(&key) {
                            self.diags.error(
                                "E_DUPLICATE_CONST",
                                format!("duplicate const definition `{}`", cd.name.node),
                                cd.name.span,
                            );
                            continue;
                        }
                        self.const_asts_by_mod_name.insert(key.clone(), cd.clone());
                        if cd.is_pub {
                            self.module_exports[m_idx].insert(
                                cd.name.node.clone(),
                                ResolvedImport::Const(mod_id, cd.name.node.clone()),
                            );
                        }
                        const_order.push(key);
                    }
                    ast::Item::Fn(f) => {
                        let id = FnId(self.fn_sigs.len() as u32);
                        let display_name = match &f.assoc_type {
                            Some(tp) => {
                                let p: Vec<&str> = tp.iter().map(|s| s.node.as_str()).collect();
                                format!("{}.{}", p.join("::"), f.name.node)
                            }
                            None => f.name.node.clone(),
                        };
                        let stored_name = if f.assoc_type.is_some() {
                            display_name.clone()
                        } else {
                            f.name.node.clone()
                        };
                        self.fn_sigs.push(FnSig {
                            id,
                            module_id: mod_id,
                            name: stored_name,
                            display_name,
                            assoc_type: None,
                            is_pub: f.is_pub,
                            is_closure: false,
                            capture_tys: Vec::new(),
                            is_effectful: f.effect.is_some(),
                            effect_ceiling: None,
                            effect_param_vars: Vec::new(),
                            explicit_params: Vec::new(),
                            params: Vec::new(),
                            ret_ty: Ty::unit(),
                            is_polymorphic: false,
                            scheme: FnScheme::default(),
                            span: f.span,
                        });
                        self.direct_effects.push(EffectSet::new());
                        self.call_graph.push(Vec::new());
                        fn_asts.push((mod_id, f));
                        if f.assoc_type.is_some() {
                            pending_assoc_fns.push((mod_id, id, f));
                        } else {
                            let key = (mod_id, f.name.node.clone());
                            self.fn_by_mod_name.entry(key).or_default().push(id);
                            if f.is_pub {
                                match self.module_exports[m_idx].get_mut(&f.name.node) {
                                    Some(ResolvedImport::Fns(v)) => v.push(id),
                                    _ => {
                                        self.module_exports[m_idx].insert(
                                            f.name.node.clone(),
                                            ResolvedImport::Fns(vec![id]),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Bind flat associated functions (`fn Type.func`) to their nominal type in the same module.
        for (mod_id, fn_id, f) in pending_assoc_fns {
            let assoc_path = f.assoc_type.as_ref().unwrap();
            let target_name = if assoc_path.len() == 1 {
                assoc_path[0].node.clone()
            } else {
                assoc_path.last().unwrap().node.clone()
            };
            if assoc_path.len() > 1 {
                self.diags.error(
                    "E_ASSOC_FOREIGN_TYPE",
                    format!(
                        "associated function `{}.{}` must be declared in the defining module of `{target_name}`",
                        assoc_path.iter().map(|s| s.node.as_str()).collect::<Vec<_>>().join("::"),
                        f.name.node
                    ),
                    f.span,
                );
                continue;
            }
            if let Some(&def_id) = self.nominal_by_mod_name.get(&(mod_id, target_name.clone())) {
                if self.assoc_fns.contains_key(&(def_id, f.name.node.clone())) {
                    self.diags.error(
                        "E_DUPLICATE_FN",
                        format!(
                            "duplicate associated function `{target_name}.{}`",
                            f.name.node
                        ),
                        f.name.span,
                    );
                } else {
                    self.assoc_fns.insert((def_id, f.name.node.clone()), fn_id);
                    self.fn_sigs[fn_id.0 as usize].assoc_type = Some(def_id);
                }
            } else {
                self.diags.error(
                    "E_UNKNOWN_TYPE",
                    format!(
                        "cannot declare associated function `{target_name}.{}`: nominal type `{target_name}` is not defined in module `{}`",
                        f.name.node, self.module_names[mod_id.0 as usize]
                    ),
                    f.span,
                );
            }
        }

        // =====================================================================
        // Pass 0.5: Fixed-point `use` & transitive `pub use` export resolution
        // =====================================================================
        self.resolve_all_uses(&use_asts);

        // Inject prelude stdlib collection nominals (`Vec`, `Map`, `Buffer`) into every
        // module's scope when their backing stdlib module is loaded, unless shadowed by a
        // local declaration or explicit `use`.
        const PRELUDE_COLLECTIONS: &[(&str, &str)] = &[
            ("std::vec", "Vec"),
            ("std::map", "Map"),
            ("std::buffer", "Buffer"),
        ];
        for &(src_mod_name, type_name) in PRELUDE_COLLECTIONS {
            if let Some(&src_mod) = self.mod_by_name.get(src_mod_name)
                && let Some(item) = self.module_exports[src_mod.0 as usize]
                    .get(type_name)
                    .cloned()
            {
                for m_idx in 0..self.module_names.len() {
                    let mod_id = ModuleId(m_idx as u32);
                    if mod_id == src_mod
                        || self
                            .nominal_by_mod_name
                            .contains_key(&(mod_id, type_name.to_string()))
                        || self
                            .aliases_by_mod_name
                            .contains_key(&(mod_id, type_name.to_string()))
                        || self.imported_items[m_idx].contains_key(type_name)
                    {
                        continue;
                    }
                    self.imported_items[m_idx].insert(type_name.to_string(), item.clone());
                }
            }
        }

        // =====================================================================
        // Pass 1: Resolve nominal `type` bodies, validate aliases, evaluate `const`s,
        //         and resolve `fn` signatures + check UFCS overload signature collisions
        // =====================================================================
        // Validate every alias expands without cycles (even if unused!).
        let alias_keys: Vec<(ModuleId, String)> = self.aliases_by_mod_name.keys().cloned().collect();
        for (mod_id, aname) in alias_keys {
            self.cur_module_id = mod_id;
            let entry = self.aliases_by_mod_name[&(mod_id, aname.clone())].clone();
            let mut dummy_targs = Vec::new();
            let mut dummy_cargs = Vec::new();
            for tp in &entry.decl.type_params {
                match tp {
                    ast::TypeParam::Type { .. } => dummy_targs.push(self.subst.fresh_var()),
                    ast::TypeParam::Const { .. } => dummy_cargs.push(self.subst.fresh_const_var()),
                    ast::TypeParam::Row { .. } => {}
                }
            }
            let _ = self.expand_alias(mod_id, &aname, &dummy_targs, &dummy_cargs, entry.decl.span);
        }

        for &(def_id, mod_id, td) in &type_asts {
            self.cur_module_id = mod_id;
            let mut tp_scope = TypeParamScope::default();
            {
                let def = &self.nominal_defs[def_id.0 as usize];
                for gp in &def.explicit_params {
                    match gp {
                        GenericParamSpec::Type { name, var } => {
                            tp_scope.type_vars.insert(name.clone(), *var);
                        }
                        GenericParamSpec::Const { name, var } => {
                            tp_scope.const_vars.insert(name.clone(), *var);
                        }
                        GenericParamSpec::Row { name, var, .. } => {
                            tp_scope.record_rows.insert(name.clone(), *var);
                        }
                        GenericParamSpec::Effect { name, var } => {
                            tp_scope.effect_rows.insert(name.clone(), *var);
                        }
                    }
                }
            }
            self.type_param_scope = tp_scope;
            let body = self.resolve_nominal_body(&td.body);
            self.type_param_scope = TypeParamScope::default();
            self.nominal_defs[def_id.0 as usize].body = body;
        }

        for (id, _, td) in &type_asts {
            self.validate_repr(td, *id);
        }
        // Dependency-ordered checked `const` evaluation (`E_CONST_EVAL` on cycles/overflow/underflow).
        for (mod_id, cname) in const_order {
            self.cur_module_id = mod_id;
            let span = self.const_asts_by_mod_name[&(mod_id, cname.clone())].span;
            let _ = self.ensure_const_evaluated(mod_id, &cname, span);
        }

        // Resolve function signatures (binding explicit type/const/row/effect params + lacks constraints).
        for (idx, (mod_id, f)) in fn_asts.iter().enumerate() {
            self.cur_module_id = *mod_id;
            let mut tp_scope = TypeParamScope::default();
            let mut explicit_params = Vec::new();
            for tp in &f.type_params {
                match tp {
                    ast::TypeParam::Type { name, .. } => {
                        let vid = self.subst.fresh_var_id();
                        tp_scope.type_vars.insert(name.node.clone(), vid);
                        explicit_params.push(GenericParamSpec::Type {
                            name: name.node.clone(),
                            var: vid,
                        });
                    }
                    ast::TypeParam::Row { name, lacks, .. } => {
                        let lack_set: BTreeSet<String> =
                            lacks.iter().map(|s| s.node.clone()).collect();
                        let rid = self.subst.fresh_record_row(lack_set.clone());
                        tp_scope.record_rows.insert(name.node.clone(), rid);
                        // Also allow lowercase param `e` (with no lacks) to act as an effect variable
                        // when referenced in `effect<e> fn(...)`.
                        if lack_set.is_empty() {
                            let eid = self.subst.fresh_effect_row_open(EffectSet::new());
                            tp_scope.effect_rows.insert(name.node.clone(), eid);
                        }
                        explicit_params.push(GenericParamSpec::Row {
                            name: name.node.clone(),
                            var: rid,
                            lacks: lack_set,
                        });
                    }
                    ast::TypeParam::Const { name, ty, .. } => {
                        let cty = self.resolve_type_expr(ty);
                        if !matches!(self.subst.resolve(&cty), Ty::Concrete(HirType::Int(IntKind::Usize))) {
                            self.diags.error(
                                "E_CONST_TYPE",
                                format!(
                                    "const generic parameter `{}` must have type `usize`, found `{}`",
                                    name.node,
                                    self.subst.format_ty(&cty)
                                ),
                                ty.span,
                            );
                        }
                        let cid = self.subst.fresh_var_id();
                        tp_scope.const_vars.insert(name.node.clone(), cid);
                        explicit_params.push(GenericParamSpec::Const {
                            name: name.node.clone(),
                            var: cid,
                        });
                    }
                }
            }
            self.type_param_scope = tp_scope;

            let effect_ceiling = f.effect.as_ref().and_then(|e| {
                e.explicit_tags.as_ref().map(|tags| {
                    let mut set = BTreeSet::new();
                    for tag in tags {
                        if let Some(et) = EffectTag::from_name(&tag.node) {
                            set.insert(et);
                        } else if self.type_param_scope.effect_rows.contains_key(&tag.node) {
                            // Effect polymorphism variable `effect<e> fn` -> open ceiling
                            return set;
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
            // If `effect<e> fn` mentioned an effect row variable, treat ceiling as unconstrained (open).
            let effect_ceiling = if let Some(e) = &f.effect
                && let Some(tags) = &e.explicit_tags
                && tags.iter().any(|t| self.type_param_scope.effect_rows.contains_key(&t.node))
            {
                None
            } else {
                effect_ceiling
            };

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
                None if f.foreign.is_some() => Ty::unit(),
                None => self.subst.fresh_var(),
            };
            self.type_param_scope = TypeParamScope::default();

            let mut eff_param_vars = BTreeSet::new();
            for (_, _, _, pty) in &params {
                self.collect_effect_vars_in_ty(pty, &mut eff_param_vars);
            }

            let sig = &mut self.fn_sigs[idx];
            sig.effect_ceiling = effect_ceiling;
            sig.effect_param_vars = eff_param_vars.into_iter().collect();
            sig.explicit_params = explicit_params;
            sig.params = params;
            sig.ret_ty = ret_ty;
            self.validate_foreign(f, idx);
        }

        // Validate overload sets: reject duplicate identical receiver signatures within a module
        // (`E_DUPLICATE_FN`) and across merged cross-module imports (`E_IMPORT_COLLISION`).
        self.validate_overload_collisions();
        self.check_impls(&fn_asts);
        for (idx, (_, f)) in fn_asts.iter().enumerate() {
            if self.interfaces.methods.contains_key(&idx) {
                self.generalize_fn_if_polymorphic(idx, f);
            }
        }

        // =====================================================================
        // Pass 2: Typecheck function bodies in callee-first SCC topological order
        //         and generalize polymorphic / row-polymorphic functions into `FnScheme`s
        // =====================================================================
        let sccs = self.compute_call_sccs(&fn_asts);
        let mut typed_bodies: Vec<Option<TypedBlock>> = vec![None; fn_asts.len()];

        for scc in sccs {
            // Pre-generalize explicitly-annotated const-generic functions (`fn f[const N: usize](...) -> R`)
            // before checking their bodies so self-recursive calls with modified const expressions
            // (`[0; N + 1]` / `[h, ..t]`) instantiate fresh const vars and are deterministically caught
            // as `E_POLY_RECURSION` in Stage 3 (while type-only recursive HM functions like `fn nest[T]`
            // still fail the HM occurs check with `E_TYPE_MISMATCH`).
            for &idx in &scc {
                let f_ast = fn_asts[idx].1;
                let has_const_param = f_ast
                    .type_params
                    .iter()
                    .any(|tp| matches!(tp, ast::TypeParam::Const { .. }));
                if has_const_param
                    && f_ast.ret_type.is_some()
                    && f_ast.params.iter().all(|p| p.ty.is_some())
                {
                    self.generalize_fn_if_polymorphic(idx, f_ast);
                }
            }

            for &idx in &scc {
                let (mod_id, f_ast) = fn_asts[idx];
                self.cur_module_id = self
                    .interfaces
                    .methods
                    .get(&idx)
                    .and_then(|m| m.default_module)
                    .unwrap_or(mod_id);
                self.cur_fn_idx = idx;
                self.cur_ret_ty = self.fn_sigs[idx].ret_ty.clone();
                self.next_local_id = self.fn_sigs[idx].params.len() as u32;
                self.scopes.clear();
                self.loops.clear();
                self.closure_frames.clear();
                self.smart_casts = SmartCastState::default();
                self.shadow_candidates.clear();
                self.outer_mut_used_after_shadow.clear();

                // Populate type/const/row/effect param scope from ordered `explicit_params`
                let mut body_tp = TypeParamScope::default();
                for gp in &self.fn_sigs[idx].explicit_params {
                    match gp {
                        GenericParamSpec::Type { name, var } => {
                            body_tp.type_vars.insert(name.clone(), *var);
                        }
                        GenericParamSpec::Const { name, var } => {
                            body_tp.const_vars.insert(name.clone(), *var);
                        }
                        GenericParamSpec::Row { name, var, lacks } => {
                            body_tp.record_rows.insert(name.clone(), *var);
                            if lacks.is_empty() {
                                // Reuse any matching effect row variable if present
                                let eid = self.subst.fresh_effect_row_open(EffectSet::new());
                                body_tp.effect_rows.insert(name.clone(), eid);
                            }
                        }
                        GenericParamSpec::Effect { name, var } => {
                            body_tp.effect_rows.insert(name.clone(), *var);
                        }
                    }
                }
                self.type_param_scope = body_tp;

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

                let body = if f_ast.foreign.as_ref().is_some_and(|a| !a.export) {
                    self.record_direct_effect(EffectTag::Ffi);
                    // No Blowfish body exists. Use a diverging stub for the
                    // ordinary ownership pass. Codegen emits an ABI adapter.
                    let span = f_ast.span;
                    let message = TypedExpr {
                        kind: TypedExprKind::StrLit("unlinked foreign function".into()),
                        ty: Ty::str(),
                        span,
                    };
                    let trap = TypedExpr {
                        kind: TypedExprKind::CallIntrinsic {
                            intrinsic: Intrinsic::Panic,
                            args: vec![message],
                        },
                        ty: Ty::never(),
                        span,
                    };
                    TypedBlock {
                        stmts: vec![],
                        tail: Some(Box::new(trap)),
                        ty: Ty::never(),
                        span,
                    }
                } else {
                    self.check_block(&f_ast.body, Some(&self.cur_ret_ty.clone()))
                };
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
                self.type_param_scope = TypeParamScope::default();
                self.emit_shadow_warnings();
                typed_bodies[idx] = Some(body);
            }

            // Defer defaulting until all senders and match arms in the
            // component have contributed their constraints. Never default
            // a generic parameter from the enclosing function.
            for (var, default) in std::mem::take(&mut self.mailbox_defaults) {
                if let Ty::Var(id)=self.subst.resolve(&var)
                    && !scc.iter().any(|&i| self.fn_sigs[i].explicit_params.iter().any(|p|
                        matches!(p,GenericParamSpec::Type{var,..} if self.subst.resolve(&Ty::Var(*var))==Ty::Var(id)))) {
                    let _=self.subst.unify_exact(&Ty::Var(id),&default);
                }
            }

            // Generalize each function in this SCC if it has explicit params or free
            // type/const/record-row/variant-row/effect-row variables!
            for &idx in &scc {
                self.generalize_fn_if_polymorphic(idx, fn_asts[idx].1);
            }
        }

        // Tag typo safety warning (`LANGUAGE.md §3.3`)
        let mut nominal_adt_tags: HashSet<String> = HashSet::new();
        for def in &self.nominal_defs {
            if let NominalBodyKind::Adt(arms) = &def.body {
                for tag in arms.keys() {
                    nominal_adt_tags.insert(tag.clone());
                }
            }
        }
        let mut warned_tags = HashSet::new();
        for (tag, span) in &self.constructed_tags {
            let is_implicit_iter_done = tag == "Done" && self.matched_tags.contains("Next");
            if !self.matched_tags.contains(tag)
                && !nominal_adt_tags.contains(tag)
                && !is_implicit_iter_done
                && warned_tags.insert(tag.clone())
            {
                self.diags.warning(
                    "W_UNMATCHED_TAG",
                    format!(
                        "structural variant tag `#{tag}` is constructed but never matched anywhere (possible typo?)"
                    ),
                    *span,
                );
            }
        }

        // =====================================================================
        // Pass 3: Inter-procedural effect propagation (fixed-point) + ceiling verification
        // =====================================================================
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
            if let Some(m) = self.interfaces.methods.get(&idx)
                && let Some(tags) = m
                    .contract
                    .effect
                    .as_ref()
                    .and_then(|e| e.explicit_tags.as_ref())
            {
                if inferred_effects[idx]
                    .iter()
                    .any(|e| !tags.iter().any(|t| t.node == e.to_string()))
                {
                    self.diags.error(
                        "E_EFFECT_CEILING",
                        "implementation exceeds interface effect ceiling",
                        sig.span,
                    );
                }
            }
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

        // =====================================================================
        // Pass 4: Stage 3 Monomorphizer + Concrete Hybrid Layout Lowering
        // =====================================================================
        let mut final_bodies: Vec<TypedBlock> = typed_bodies
            .into_iter()
            .map(|b| b.expect("every function body must be checked"))
            .collect();
        // Append lifted closure bodies so `final_bodies.len() == self.fn_sigs.len()`.
        let lifted = std::mem::take(&mut self.lifted_closures);
        for (cid, cbody) in lifted {
            debug_assert_eq!(cid.0 as usize, final_bodies.len());
            final_bodies.push(cbody);
        }
        let raw_thunks = std::mem::take(&mut self.expect_exit_thunks);
        let program = mono::Monomorphizer::run(self, final_bodies, inferred_effects, raw_thunks);

        // Pass 5: Disjoint-place & sibling-mutation aliasing checks.
        aliasing::check_program_aliasing(&program, self.diags);
        program
    }

    fn resolve_all_uses(&mut self, use_asts: &[(ModuleId, &ast::UseDecl)]) {
        // Track unresolved errors until fixed-point finishes so multi-hop `pub use` chains resolve first!
        let mut done: Vec<bool> = vec![false; use_asts.len()];
        loop {
            let mut progress = false;
            for (i, &(mod_id, u)) in use_asts.iter().enumerate() {
                if done[i] {
                    continue;
                }
                let parts: Vec<String> = u.path.iter().map(|s| s.node.clone()).collect();
                if parts.first().map(|s| s.as_str()) == Some("std") {
                    if parts.get(1).map(|s| s.as_str()) == Some("__os")
                        && !self.module_names[mod_id.0 as usize].starts_with("std::")
                    {
                        self.diags.error(
                            "E_PRIVATE_ITEM",
                            "`std::__os` is internal to the standard library",
                            u.span,
                        );
                        done[i] = true;
                        progress = true;
                        continue;
                    }
                    // If a real Blowfish `.bf` stdlib module is loaded for this `std::*` path,
                    // resolve it through the normal module/item export pipeline below!
                    let is_loaded_std = self.resolve_module_path_via_exports(&parts).is_some()
                        || (u.group.is_empty()
                            && parts.len() >= 2
                            && self
                                .resolve_module_path_via_exports(&parts[..parts.len() - 1])
                                .is_some());
                    if !is_loaded_std {
                        // Built-in compiler-intrinsic `std::*` namespace
                        if u.group.is_empty() {
                            let alias = u
                                .alias
                                .as_ref()
                                .map(|a| a.node.clone())
                                .unwrap_or_else(|| parts.last().cloned().unwrap_or_default());
                            self.imported_modules[mod_id.0 as usize].insert(alias, parts);
                        } else {
                            for it in &u.group {
                                let mut full = parts.clone();
                                full.push(it.name.node.clone());
                                let alias = it
                                    .alias
                                    .as_ref()
                                    .map(|a| a.node.clone())
                                    .unwrap_or_else(|| it.name.node.clone());
                                self.imported_modules[mod_id.0 as usize].insert(alias, full);
                            }
                        }
                        done[i] = true;
                        progress = true;
                        continue;
                    }
                }

                if u.group.is_empty() {
                    let alias = u
                        .alias
                        .as_ref()
                        .map(|a| a.node.clone())
                        .unwrap_or_else(|| parts.last().cloned().unwrap_or_default());
                    // Case 1: Whole path is a module (`use net::http`, `use math::vector as vec`).
                    if let Some(target_mod) = self.resolve_module_path_via_exports(&parts) {
                        let target_parts: Vec<String> = self.module_names[target_mod.0 as usize]
                            .split("::")
                            .map(|s| s.to_string())
                            .collect();
                        self.imported_modules[mod_id.0 as usize].insert(alias.clone(), target_parts);
                        if u.is_pub {
                            self.module_exports[mod_id.0 as usize]
                                .insert(alias, ResolvedImport::Module(target_mod));
                        }
                        done[i] = true;
                        progress = true;
                        continue;
                    }
                    // Case 2: `use mod_path::Item [as Alias]`.
                    if parts.len() >= 2 {
                        let mod_parts = &parts[..parts.len() - 1];
                        let item_name = parts.last().unwrap();
                        if let Some(src_mod) = self.resolve_module_path_via_exports(mod_parts) {
                            if let Some(exported) =
                                self.module_exports[src_mod.0 as usize].get(item_name).cloned()
                            {
                                self.register_imported_item(
                                    mod_id,
                                    u.is_pub,
                                    &alias,
                                    exported,
                                );
                                done[i] = true;
                                progress = true;
                            } else if parts[0] == "std"
                                && matches!(
                                    item_name.as_str(),
                                    "File"
                                        | "TcpStream"
                                        | "TcpListener"
                                        | "UdpSocket"
                                        | "ChildProcess"
                                )
                            {
                                // Built-in OS handle types are pre-registered in `resolve_type_expr`.
                                done[i] = true;
                                progress = true;
                            }
                        }
                    }
                } else {
                    // Grouped import: `use a::b::{C, d as e}`
                    if let Some(src_mod) = self.resolve_module_path_via_exports(&parts) {
                        let is_builtin_handle = |name: &str| {
                            parts.first().map(|s| s.as_str()) == Some("std")
                                && matches!(
                                    name,
                                    "File"
                                        | "TcpStream"
                                        | "TcpListener"
                                        | "UdpSocket"
                                        | "ChildProcess"
                                )
                        };
                        let mut all_resolved = true;
                        for it in &u.group {
                            if !self.module_exports[src_mod.0 as usize].contains_key(&it.name.node)
                                && !is_builtin_handle(&it.name.node)
                            {
                                all_resolved = false;
                                break;
                            }
                        }
                        if all_resolved {
                            for it in &u.group {
                                if let Some(exported) = self.module_exports[src_mod.0 as usize]
                                    .get(&it.name.node)
                                    .cloned()
                                {
                                    let alias = it
                                        .alias
                                        .as_ref()
                                        .map(|a| a.node.clone())
                                        .unwrap_or_else(|| it.name.node.clone());
                                    self.register_imported_item(mod_id, u.is_pub, &alias, exported);
                                }
                            }
                            done[i] = true;
                            progress = true;
                        }
                    }
                }
            }
            if !progress {
                break;
            }
        }

        // Emit diagnostics for any remaining unresolved `use` declarations!
        for (i, &(mod_id, u)) in use_asts.iter().enumerate() {
            if done[i] {
                continue;
            }
            let parts: Vec<String> = u.path.iter().map(|s| s.node.clone()).collect();
            if u.group.is_empty() {
                if parts.len() >= 2 {
                    let mod_parts = &parts[..parts.len() - 1];
                    let item_name = parts.last().unwrap();
                    if let Some(src_mod) = self.resolve_module_path_via_exports(mod_parts) {
                        if self.has_private_item_in_module(src_mod, item_name) {
                            self.diags.error(
                                "E_PRIVATE_ITEM",
                                format!(
                                    "item `{item_name}` is private to module `{}`",
                                    self.module_names[src_mod.0 as usize]
                                ),
                                u.span,
                            );
                        } else {
                            self.diags.error(
                                "E_UNKNOWN_IMPORT",
                                format!(
                                    "module `{}` has no exported item `{item_name}`",
                                    self.module_names[src_mod.0 as usize]
                                ),
                                u.span,
                            );
                        }
                    } else {
                        self.diags.error(
                            "E_UNKNOWN_MODULE",
                            format!("unknown module `{}`", parts.join("::")),
                            u.span,
                        );
                    }
                } else {
                    self.diags.error(
                        "E_UNKNOWN_MODULE",
                        format!("unknown module `{}`", parts.join("::")),
                        u.span,
                    );
                }
            } else if let Some(src_mod) = self.resolve_module_path_via_exports(&parts) {
                for it in &u.group {
                    if let Some(exported) =
                        self.module_exports[src_mod.0 as usize].get(&it.name.node).cloned()
                    {
                        let alias = it
                            .alias
                            .as_ref()
                            .map(|a| a.node.clone())
                            .unwrap_or_else(|| it.name.node.clone());
                        self.register_imported_item(mod_id, u.is_pub, &alias, exported);
                    } else if self.has_private_item_in_module(src_mod, &it.name.node) {
                        self.diags.error(
                            "E_PRIVATE_ITEM",
                            format!(
                                "item `{}` is private to module `{}`",
                                it.name.node, self.module_names[src_mod.0 as usize]
                            ),
                            it.name.span,
                        );
                    } else {
                        self.diags.error(
                            "E_UNKNOWN_IMPORT",
                            format!(
                                "module `{}` has no exported item `{}`",
                                self.module_names[src_mod.0 as usize], it.name.node
                            ),
                            it.name.span,
                        );
                    }
                }
            } else {
                self.diags.error(
                    "E_UNKNOWN_MODULE",
                    format!("unknown module `{}`", parts.join("::")),
                    u.span,
                );
            }
        }
    }

    fn resolve_module_path_via_exports(&self, parts: &[String]) -> Option<ModuleId> {
        let joined = parts.join("::");
        if let Some(&id) = self.mod_by_name.get(&joined) {
            return Some(id);
        }
        // Walk through `pub use` re-exported modules (`a::reexported_mod`).
        if parts.len() >= 2 {
            let prefix = &parts[..parts.len() - 1];
            let last = parts.last().unwrap();
            if let Some(parent_mod) = self.resolve_module_path_via_exports(prefix)
                && let Some(ResolvedImport::Module(m)) =
                    self.module_exports[parent_mod.0 as usize].get(last)
            {
                return Some(*m);
            }
        }
        None
    }

    fn has_private_item_in_module(&self, mod_id: ModuleId, name: &str) -> bool {
        let key = (mod_id, name.to_string());
        self.nominal_by_mod_name.contains_key(&key)
            || self.aliases_by_mod_name.contains_key(&key)
            || self.const_asts_by_mod_name.contains_key(&key)
            || self.fn_by_mod_name.contains_key(&key)
    }

    fn register_imported_item(
        &mut self,
        mod_id: ModuleId,
        is_pub: bool,
        alias: &str,
        item: ResolvedImport,
    ) {
        let m = mod_id.0 as usize;
        match &item {
            ResolvedImport::Fns(ids) => {
                let entry = self.imported_fns[m].entry(alias.to_string()).or_default();
                for &id in ids {
                    if !entry.contains(&id) {
                        entry.push(id);
                    }
                }
                if is_pub {
                    match self.module_exports[m].get_mut(alias) {
                        Some(ResolvedImport::Fns(exp_v)) => {
                            for &id in ids {
                                if !exp_v.contains(&id) {
                                    exp_v.push(id);
                                }
                            }
                        }
                        _ => {
                            self.module_exports[m]
                                .insert(alias.to_string(), ResolvedImport::Fns(ids.clone()));
                        }
                    }
                }
            }
            ResolvedImport::Module(target_mod) => {
                let target_parts: Vec<String> = self.module_names[target_mod.0 as usize]
                    .split("::")
                    .map(|s| s.to_string())
                    .collect();
                self.imported_modules[m].insert(alias.to_string(), target_parts);
                if is_pub {
                    self.module_exports[m]
                        .insert(alias.to_string(), ResolvedImport::Module(*target_mod));
                }
            }
            _ => {
                self.imported_items[m].insert(alias.to_string(), item.clone());
                if is_pub {
                    self.module_exports[m].insert(alias.to_string(), item);
                }
            }
        }
    }

    fn validate_overload_collisions(&mut self) {
        // 1. Check duplicate identical receiver signatures within each module's own `fn` definitions.
        let local_sets: Vec<((ModuleId, String), Vec<FnId>)> = self
            .fn_by_mod_name
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for ((_, name), ids) in local_sets {
            for i in 0..ids.len() {
                for j in (i + 1)..ids.len() {
                    let a = &self.fn_sigs[ids[i].0 as usize];
                    let b = &self.fn_sigs[ids[j].0 as usize];
                    let pa = a.params.first().map(|(_, _, _, t)| t);
                    let pb = b.params.first().map(|(_, _, _, t)| t);
                    if overload::receiver_signatures_collide(&self.subst, &self.nominal_defs, pa, pb)
                    {
                        self.diags.error(
                            "E_DUPLICATE_FN",
                            format!(
                                "duplicate function definition `{name}` with identical receiver signature"
                            ),
                            b.span,
                        );
                    }
                }
            }
        }

        // 2. Check cross-module imported UFCS overload collisions (`E_IMPORT_COLLISION`).
        let mod_count = self.module_names.len();
        for m in 0..mod_count {
            let mod_id = ModuleId(m as u32);
            let imported: Vec<(String, Vec<FnId>)> = self.imported_fns[m]
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (name, imp_ids) in imported {
                let mut combined = imp_ids.clone();
                if let Some(local_ids) = self.fn_by_mod_name.get(&(mod_id, name.clone())) {
                    for &lid in local_ids {
                        if !combined.contains(&lid) {
                            combined.push(lid);
                        }
                    }
                }
                for i in 0..combined.len() {
                    for j in (i + 1)..combined.len() {
                        let a = &self.fn_sigs[combined[i].0 as usize];
                        let b = &self.fn_sigs[combined[j].0 as usize];
                        if a.module_id == b.module_id {
                            continue;
                        }
                        let pa = a.params.first().map(|(_, _, _, t)| t);
                        let pb = b.params.first().map(|(_, _, _, t)| t);
                        if overload::receiver_signatures_collide(
                            &self.subst,
                            &self.nominal_defs,
                            pa,
                            pb,
                        ) {
                            self.diags.error(
                                "E_IMPORT_COLLISION",
                                format!(
                                    "conflicting imported overloads for `{name}` with identical receiver signature (disambiguate with `use ... as ...`)"
                                ),
                                b.span,
                            );
                        }
                    }
                }
            }
        }
    }

    fn collect_effect_vars_in_ty(&self, ty: &Ty, out: &mut BTreeSet<u32>) {
        match self.subst.resolve(ty) {
            Ty::Fn {
                inout: _,
                params,
                ret,
                effect,
            } => {
                let (_, is_open) = self.subst.effect_row_info(effect);
                if is_open {
                    out.insert(self.subst.find_effect_row(effect));
                }
                for p in params {
                    self.collect_effect_vars_in_ty(&p, out);
                }
                self.collect_effect_vars_in_ty(&ret, out);
            }
            Ty::DynArray(i)
            | Ty::Weak(i)
            | Ty::RawVal(i)
            | Ty::Nullable(i)
            | Ty::CheckedOverflow(i)
            | Ty::Array(i, _) => self.collect_effect_vars_in_ty(&i, out),
            Ty::Handle(_, k, v) => {
                self.collect_effect_vars_in_ty(&k, out);
                self.collect_effect_vars_in_ty(&v, out);
            }
            Ty::Tuple(es) => {
                for e in es {
                    self.collect_effect_vars_in_ty(&e, out);
                }
            }
            Ty::Nominal { args, .. } => {
                for a in args {
                    self.collect_effect_vars_in_ty(&a, out);
                }
            }
            Ty::Record { fields, .. } => {
                for rf in fields.values() {
                    self.collect_effect_vars_in_ty(&rf.ty, out);
                }
            }
            Ty::Variant { arms, .. } => {
                for ps in arms.values() {
                    for p in ps {
                        self.collect_effect_vars_in_ty(p, out);
                    }
                }
            }
            _ => {}
        }
    }

    /// Computes Tarjan's SCCs over static AST function calls in callee-first topological order.
    fn compute_call_sccs(&self, fn_asts: &[(ModuleId, &ast::FnDecl)]) -> Vec<Vec<usize>> {
        let n = fn_asts.len();
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (idx, (mod_id, f)) in fn_asts.iter().enumerate() {
            let mod_id = self
                .interfaces
                .methods
                .get(&idx)
                .and_then(|m| m.default_module.as_ref())
                .unwrap_or(mod_id);
            let mut refs = CalledRefs::default();
            for (name, path) in &self.imported_modules[mod_id.0 as usize] {
                if path == &["std", "meta"] {
                    refs.meta_modules.insert(name.clone());
                }
            }
            collect_called_refs_in_block(&f.body, &mut refs);
            let mut seen = HashSet::new();
            for cname in refs.idents {
                for (&id, method) in &self.interfaces.methods {
                    if method.name == cname && id != idx {
                        edges[idx].push(id);
                    }
                }
                for target_id in self.lookup_fn_candidates_in_module(*mod_id, &cname) {
                    if seen.insert(target_id.0 as usize) {
                        edges[idx].push(target_id.0 as usize);
                    }
                }
            }
            for (prefix, fname) in refs.qualified {
                if let Some(src_mod) = self.resolve_module_prefix_in(*mod_id, &prefix) {
                    if let Some(ids) = self.fn_by_mod_name.get(&(src_mod, fname.clone())) {
                        for &target_id in ids {
                            if seen.insert(target_id.0 as usize) {
                                edges[idx].push(target_id.0 as usize);
                            }
                        }
                    }
                    if let Some(ResolvedImport::Fns(ids)) =
                        self.module_exports[src_mod.0 as usize].get(&fname)
                    {
                        for &target_id in ids {
                            if seen.insert(target_id.0 as usize) {
                                edges[idx].push(target_id.0 as usize);
                            }
                        }
                    }
                }
            }
            for (type_path, mname) in refs.assoc {
                if let Some(def_id) = self.lookup_nominal_path_readonly(*mod_id, &type_path)
                    && let Some(&target_id) = self.assoc_fns.get(&(def_id, mname))
                {
                    if seen.insert(target_id.0 as usize) {
                        edges[idx].push(target_id.0 as usize);
                    }
                }
            }
        }

        struct Tarjan<'e> {
            edges: &'e [Vec<usize>],
            index: usize,
            indices: Vec<Option<usize>>,
            lowlink: Vec<usize>,
            on_stack: Vec<bool>,
            stack: Vec<usize>,
            sccs: Vec<Vec<usize>>,
        }
        impl<'e> Tarjan<'e> {
            fn strongconnect(&mut self, v: usize) {
                self.indices[v] = Some(self.index);
                self.lowlink[v] = self.index;
                self.index += 1;
                self.stack.push(v);
                self.on_stack[v] = true;

                for &w in &self.edges[v] {
                    if self.indices[w].is_none() {
                        self.strongconnect(w);
                        self.lowlink[v] = self.lowlink[v].min(self.lowlink[w]);
                    } else if self.on_stack[w] {
                        self.lowlink[v] = self.lowlink[v].min(self.indices[w].unwrap());
                    }
                }

                if self.lowlink[v] == self.indices[v].unwrap() {
                    let mut scc = Vec::new();
                    while let Some(w) = self.stack.pop() {
                        self.on_stack[w] = false;
                        scc.push(w);
                        if w == v {
                            break;
                        }
                    }
                    self.sccs.push(scc);
                }
            }
        }

        let mut t = Tarjan {
            edges: &edges,
            index: 0,
            indices: vec![None; n],
            lowlink: vec![0; n],
            on_stack: vec![false; n],
            stack: Vec::new(),
            sccs: Vec::new(),
        };
        for v in 0..n {
            if t.indices[v].is_none() {
                t.strongconnect(v);
            }
        }
        // Tarjan already emits SCCs in reverse topological order (callees first!).
        t.sccs
    }

    fn generalize_fn_if_polymorphic(&mut self, idx: usize, f_ast: &ast::FnDecl) {
        let mut param_tvars = BTreeSet::new();
        let mut param_cvars = BTreeSet::new();
        let mut param_rrows = BTreeSet::new();
        let mut param_vrows = BTreeSet::new();
        let mut param_erows = BTreeSet::new();

        let param_tys: Vec<Ty> = self.fn_sigs[idx]
            .params
            .iter()
            .map(|(_, _, _, t)| t.clone())
            .collect();
        for pt in &param_tys {
            self.collect_free_vars(
                pt,
                &mut param_tvars,
                &mut param_cvars,
                &mut param_rrows,
                &mut param_vrows,
                &mut param_erows,
            );
        }

        let has_explicit = !f_ast.type_params.is_empty();
        if !has_explicit
            && param_tvars.is_empty()
            && param_cvars.is_empty()
            && param_rrows.is_empty()
            && param_vrows.is_empty()
            && param_erows.is_empty()
        {
            return;
        }

        // Collect all free vars across explicit params, params, and ret_ty!
        let ret_ty = self.fn_sigs[idx].ret_ty.clone();
        let mut all_tvars = param_tvars;
        let mut all_cvars = param_cvars;
        let mut all_rrows = param_rrows;
        let mut all_vrows = param_vrows;
        let mut all_erows = param_erows;

        let explicit_params = self.fn_sigs[idx].explicit_params.clone();
        for gp in &explicit_params {
            match gp {
                GenericParamSpec::Type { var, .. } => {
                    if let Ty::Var(root_v) = self.subst.resolve(&Ty::Var(*var)) {
                        all_tvars.insert(root_v);
                    }
                }
                GenericParamSpec::Const { var, .. } => {
                    let dim = self.subst.resolve_const_dim_lossy(&ConstDim::Var(*var));
                    dim.collect_vars(&mut all_cvars);
                }
                GenericParamSpec::Row { var, .. } => {
                    all_rrows.insert(self.subst.find_record_row(*var));
                }
                GenericParamSpec::Effect { var, .. } => {
                    all_erows.insert(self.subst.find_effect_row(*var));
                }
            }
        }
        self.collect_free_vars(
            &ret_ty,
            &mut all_tvars,
            &mut all_cvars,
            &mut all_rrows,
            &mut all_vrows,
            &mut all_erows,
        );

        // Also include any parent variant rows referenced by narrowed variant rows!
        let vrows_snapshot: Vec<u32> = all_vrows.iter().copied().collect();
        for vr in vrows_snapshot {
            if let Some((parent, _)) = self.subst.variant_narrow_links.get(&vr) {
                all_vrows.insert(self.subst.find_variant_row(*parent));
            }
        }

        let record_rows: Vec<(u32, BTreeSet<String>)> = all_rrows
            .into_iter()
            .map(|r| (r, self.subst.record_row_lacks(r)))
            .collect();
        let variant_rows: Vec<(u32, Option<(u32, BTreeSet<String>)>)> = all_vrows
            .into_iter()
            .map(|v| (v, self.subst.variant_narrow_links.get(&v).cloned()))
            .collect();

        let sig = &mut self.fn_sigs[idx];
        sig.is_polymorphic = true;
        sig.scheme = FnScheme {
            type_vars: all_tvars.into_iter().collect(),
            const_vars: all_cvars.into_iter().collect(),
            record_rows,
            variant_rows,
            effect_rows: all_erows.into_iter().collect(),
        };
    }

    fn collect_free_vars(
        &self,
        ty: &Ty,
        tvars: &mut BTreeSet<u32>,
        cvars: &mut BTreeSet<u32>,
        rrows: &mut BTreeSet<u32>,
        vrows: &mut BTreeSet<u32>,
        erows: &mut BTreeSet<u32>,
    ) {
        match self.subst.resolve(ty) {
            Ty::Var(id) => {
                tvars.insert(id);
            }
            Ty::DynArray(i)
            | Ty::Weak(i)
            | Ty::RawVal(i)
            | Ty::Nullable(i)
            | Ty::CheckedOverflow(i) => {
                self.collect_free_vars(&i, tvars, cvars, rrows, vrows, erows);
            }
            Ty::Array(i, dim) => {
                self.collect_free_vars(&i, tvars, cvars, rrows, vrows, erows);
                dim.collect_vars(cvars);
            }
            Ty::Handle(_, k, v) => {
                self.collect_free_vars(&k, tvars, cvars, rrows, vrows, erows);
                self.collect_free_vars(&v, tvars, cvars, rrows, vrows, erows);
            }
            Ty::Range(_, Some(e)) => self.collect_free_vars(&e, tvars, cvars, rrows, vrows, erows),
            Ty::Tuple(es) => {
                for e in es {
                    self.collect_free_vars(&e, tvars, cvars, rrows, vrows, erows);
                }
            }
            Ty::Nominal {
                args, const_args, ..
            } => {
                for a in args {
                    self.collect_free_vars(&a, tvars, cvars, rrows, vrows, erows);
                }
                for c in const_args {
                    c.collect_vars(cvars);
                }
            }
            Ty::Fn {
                inout: _,
                params,
                ret,
                effect,
            } => {
                for p in params {
                    self.collect_free_vars(&p, tvars, cvars, rrows, vrows, erows);
                }
                self.collect_free_vars(&ret, tvars, cvars, rrows, vrows, erows);
                let (_, is_open) = self.subst.effect_row_info(effect);
                if is_open {
                    erows.insert(self.subst.find_effect_row(effect));
                }
            }
            Ty::Record { fields, tail } => {
                for rf in fields.values() {
                    self.collect_free_vars(&rf.ty, tvars, cvars, rrows, vrows, erows);
                }
                if let Some(r) = tail {
                    rrows.insert(self.subst.find_record_row(r));
                }
            }
            Ty::Variant { arms, open_var } => {
                for ps in arms.values() {
                    for p in ps {
                        self.collect_free_vars(p, tvars, cvars, rrows, vrows, erows);
                    }
                }
                if let Some(v) = open_var {
                    vrows.insert(self.subst.find_variant_row(v));
                }
            }
            _ => {}
        }
    }

    fn resolve_type_arg_as_type(&mut self, arg: &ast::TypeArg) -> Ty {
        match arg {
            ast::TypeArg::Type(te) => self.resolve_type_expr(te),
            ast::TypeArg::Const(ce) => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    "expected a type argument, found a const expression",
                    ce.span,
                );
                self.subst.fresh_var()
            }
            ast::TypeArg::EffectRow { span: sp, .. } => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    "expected a type argument, found an effect row",
                    *sp,
                );
                self.subst.fresh_var()
            }
        }
    }

    fn resolve_type_arg_as_const(&mut self, arg: &ast::TypeArg) -> ConstDim {
        match arg {
            ast::TypeArg::Const(ce) => self.resolve_const_dim_ast(ce),
            ast::TypeArg::Type(te) => {
                // `N` parsed as a 1-segment `Named` type expression in ambiguous position
                if let ast::TypeExprKind::Named { path, args } = &te.kind
                    && args.is_empty()
                {
                    let ce = ast::ConstExpr {
                        kind: ast::ConstExprKind::Path(path.clone()),
                        span: te.span,
                    };
                    return self.resolve_const_dim_ast(&ce);
                }
                self.diags.error(
                    "E_CONST_EVAL",
                    "expected a `usize` const generic argument, found a type",
                    te.span,
                );
                self.subst.fresh_const_var()
            }
            ast::TypeArg::EffectRow { span: sp, .. } => {
                self.diags.error(
                    "E_CONST_EVAL",
                    "expected a `usize` const generic argument, found an effect row",
                    *sp,
                );
                self.subst.fresh_const_var()
            }
        }
    }

    fn instantiate_fn_scheme(
        &mut self,
        callee_idx: usize,
        explicit_type_args: &[ast::TypeArg],
        span: Span,
    ) -> (Vec<(bool, Ty)>, Ty, Option<CallInst>) {
        let sig = self.fn_sigs[callee_idx].clone();
        if !sig.is_polymorphic {
            if !explicit_type_args.is_empty() {
                self.diags.error(
                    "E_TYPE_ARITY",
                    format!(
                        "function `{}` takes 0 type arguments, found {}",
                        sig.name,
                        explicit_type_args.len()
                    ),
                    span,
                );
            }
            let params = sig
                .params
                .into_iter()
                .map(|(_, _, is_mut, ty)| (is_mut, ty))
                .collect();
            return (params, sig.ret_ty, None);
        }

        let mut tv_map: HashMap<u32, Ty> = HashMap::new();
        for &v in &sig.scheme.type_vars {
            tv_map.insert(v, self.subst.fresh_var());
        }
        let mut cv_map: HashMap<u32, ConstDim> = HashMap::new();
        for &c in &sig.scheme.const_vars {
            cv_map.insert(c, self.subst.fresh_const_var());
        }
        let mut er_map: HashMap<u32, u32> = HashMap::new();
        for &e in &sig.scheme.effect_rows {
            let (base_tags, is_open) = self.subst.effect_row_info(e);
            let fresh_e = if is_open {
                self.subst.fresh_effect_row_open(base_tags)
            } else {
                self.subst.fresh_effect_row_closed(base_tags)
            };
            er_map.insert(e, fresh_e);
        }

        // Apply any explicit call-site type/const arguments (`id[Int](42)`, `zeros[u8, 64]()`).
        let explicit_non_row: Vec<&GenericParamSpec> = sig
            .explicit_params
            .iter()
            .filter(|gp| {
                matches!(
                    gp,
                    GenericParamSpec::Type { .. } | GenericParamSpec::Const { .. }
                )
            })
            .collect();
        if !explicit_type_args.is_empty() {
            if explicit_type_args.len() != explicit_non_row.len() {
                self.diags.error(
                    "E_TYPE_ARITY",
                    format!(
                        "function `{}` expects {} generic argument(s), found {}",
                        sig.name,
                        explicit_non_row.len(),
                        explicit_type_args.len()
                    ),
                    span,
                );
            } else {
                for (gp, targ) in explicit_non_row.iter().zip(explicit_type_args.iter()) {
                    match gp {
                        GenericParamSpec::Type { var, .. } => {
                            let resolved = self.resolve_type_arg_as_type(targ);
                            let root_v = match self.subst.resolve(&Ty::Var(*var)) {
                                Ty::Var(rv) => rv,
                                _ => *var,
                            };
                            tv_map.insert(root_v, resolved);
                        }
                        GenericParamSpec::Const { var, .. } => {
                            let dim = self.resolve_type_arg_as_const(targ);
                            let root_c =
                                match self.subst.resolve_const_dim_lossy(&ConstDim::Var(*var)) {
                                    ConstDim::Var(rc) => rc,
                                    _ => *var,
                                };
                            cv_map.insert(root_c, dim);
                        }
                        _ => {}
                    }
                }
            }
        }

        let mut rr_map: HashMap<u32, u32> = HashMap::new();
        for (r, lacks) in &sig.scheme.record_rows {
            let fresh_r = self.subst.fresh_record_row(lacks.clone());
            rr_map.insert(*r, fresh_r);
        }

        let mut vr_map: HashMap<u32, u32> = HashMap::new();
        for (v, link) in &sig.scheme.variant_rows {
            if link.is_none() {
                let fresh_v = self.subst.fresh_var_id();
                let arms = match self.subst.variant_rows.get(v).cloned() {
                    Some(VariantRowState::Open { arms } | VariantRowState::Closed(arms)) => arms,
                    _ => BTreeMap::new(),
                };
                let inst_arms = arms
                    .into_iter()
                    .map(|(k, ps)| {
                        (
                            k,
                            ps.into_iter()
                                .map(|p| {
                                    self.apply_scheme_subst(
                                        &p, &tv_map, &cv_map, &rr_map, &vr_map, &er_map,
                                    )
                                })
                                .collect(),
                        )
                    })
                    .collect();
                self.subst
                    .variant_rows
                    .insert(fresh_v, VariantRowState::Open { arms: inst_arms });
                vr_map.insert(*v, fresh_v);
            }
        }
        for (v, link) in &sig.scheme.variant_rows {
            if let Some((parent, excluded)) = link {
                let mapped_parent = vr_map.get(parent).copied().unwrap_or(*parent);
                let fresh_v = self.subst.fresh_narrowed_variant_row(
                    mapped_parent,
                    excluded.clone(),
                    BTreeMap::new(),
                );
                vr_map.insert(*v, fresh_v);
            }
        }

        let inst_params: Vec<(bool, Ty)> = sig
            .params
            .iter()
            .map(|(_, _, is_mut, ty)| {
                (
                    *is_mut,
                    self.apply_scheme_subst(ty, &tv_map, &cv_map, &rr_map, &vr_map, &er_map),
                )
            })
            .collect();
        let inst_ret =
            self.apply_scheme_subst(&sig.ret_ty, &tv_map, &cv_map, &rr_map, &vr_map, &er_map);

        let call_inst = CallInst {
            type_vars: sig
                .scheme
                .type_vars
                .iter()
                .map(|v| (*v, tv_map[v].clone()))
                .collect(),
            const_vars: sig
                .scheme
                .const_vars
                .iter()
                .map(|c| (*c, cv_map[c].clone()))
                .collect(),
            record_rows: sig
                .scheme
                .record_rows
                .iter()
                .map(|(r, _)| (*r, rr_map[r]))
                .collect(),
            variant_rows: sig
                .scheme
                .variant_rows
                .iter()
                .map(|(v, _)| (*v, vr_map[v]))
                .collect(),
            effect_rows: sig
                .scheme
                .effect_rows
                .iter()
                .map(|e| (*e, er_map[e]))
                .collect(),
        };

        (inst_params, inst_ret, Some(call_inst))
    }

    fn apply_scheme_subst(
        &self,
        ty: &Ty,
        tv_map: &HashMap<u32, Ty>,
        cv_map: &HashMap<u32, ConstDim>,
        rr_map: &HashMap<u32, u32>,
        vr_map: &HashMap<u32, u32>,
        er_map: &HashMap<u32, u32>,
    ) -> Ty {
        match self.subst.resolve(ty) {
            Ty::Var(id) => tv_map.get(&id).cloned().unwrap_or(Ty::Var(id)),
            Ty::DynArray(i) => Ty::DynArray(Box::new(
                self.apply_scheme_subst(&i, tv_map, cv_map, rr_map, vr_map, er_map),
            )),
            Ty::Handle(kind, k, v) => Ty::Handle(
                kind,
                Box::new(self.apply_scheme_subst(&k, tv_map, cv_map, rr_map, vr_map, er_map)),
                Box::new(self.apply_scheme_subst(&v, tv_map, cv_map, rr_map, vr_map, er_map)),
            ),
            Ty::Weak(i) => Ty::Weak(Box::new(
                self.apply_scheme_subst(&i, tv_map, cv_map, rr_map, vr_map, er_map),
            )),
            Ty::RawVal(i) => Ty::RawVal(Box::new(
                self.apply_scheme_subst(&i, tv_map, cv_map, rr_map, vr_map, er_map),
            )),
            Ty::Nullable(i) => {
                Ty::nullable(self.apply_scheme_subst(&i, tv_map, cv_map, rr_map, vr_map, er_map))
            }
            Ty::Range(k, e) => Ty::Range(
                k,
                e.map(|x| {
                    Box::new(self.apply_scheme_subst(&x, tv_map, cv_map, rr_map, vr_map, er_map))
                }),
            ),
            Ty::CheckedOverflow(i) => Ty::CheckedOverflow(Box::new(
                self.apply_scheme_subst(&i, tv_map, cv_map, rr_map, vr_map, er_map),
            )),
            Ty::Tuple(es) => Ty::Tuple(
                es.iter()
                    .map(|e| self.apply_scheme_subst(e, tv_map, cv_map, rr_map, vr_map, er_map))
                    .collect(),
            ),
            Ty::Array(e, n) => Ty::Array(
                Box::new(self.apply_scheme_subst(&e, tv_map, cv_map, rr_map, vr_map, er_map)),
                n.substitute_vars(cv_map),
            ),
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => Ty::Nominal {
                def_id,
                args: args
                    .iter()
                    .map(|a| self.apply_scheme_subst(a, tv_map, cv_map, rr_map, vr_map, er_map))
                    .collect(),
                const_args: const_args
                    .iter()
                    .map(|c| c.substitute_vars(cv_map))
                    .collect(),
            },
            Ty::Fn {
                inout,
                params,
                ret,
                effect,
            } => {
                let root_e = self.subst.find_effect_row(effect);
                Ty::Fn {
                    inout,
                    params: params
                        .iter()
                        .map(|p| {
                            self.apply_scheme_subst(p, tv_map, cv_map, rr_map, vr_map, er_map)
                        })
                        .collect(),
                    ret: Box::new(self.apply_scheme_subst(
                        &ret, tv_map, cv_map, rr_map, vr_map, er_map,
                    )),
                    effect: er_map.get(&root_e).copied().unwrap_or(root_e),
                }
            }
            Ty::Record { fields, tail } => Ty::Record {
                fields: fields
                    .into_iter()
                    .map(|(k, rf)| {
                        (
                            k,
                            RecordFieldTy {
                                ty: self.apply_scheme_subst(
                                    &rf.ty, tv_map, cv_map, rr_map, vr_map, er_map,
                                ),
                                optional: rf.optional,
                            },
                        )
                    })
                    .collect(),
                tail: tail.map(|r| {
                    let root = self.subst.find_record_row(r);
                    rr_map.get(&root).copied().unwrap_or(root)
                }),
            },
            Ty::Variant { arms, open_var } => Ty::Variant {
                arms: arms
                    .into_iter()
                    .map(|(k, ps)| {
                        (
                            k,
                            ps.into_iter()
                                .map(|p| {
                                    self.apply_scheme_subst(
                                        &p, tv_map, cv_map, rr_map, vr_map, er_map,
                                    )
                                })
                                .collect(),
                        )
                    })
                    .collect(),
                open_var: open_var.map(|v| {
                    let root = self.subst.find_variant_row(v);
                    vr_map.get(&root).copied().unwrap_or(root)
                }),
            },
            other => other,
        }
    }

    // =========================================================================
    // Nominal, Alias, Const & Visibility Helpers
    // =========================================================================

    fn resolve_nominal_body(&mut self, te: &ast::TypeExpr) -> NominalBodyKind {
        match &te.kind {
            ast::TypeExprKind::Record { fields, tail } => {
                if tail.is_some() {
                    self.diags.error(
                        "E_OPEN_NOMINAL_RECORD",
                        "nominal `type` record declarations must be closed (cannot have `..r` row tail)",
                        te.span,
                    );
                }
                let mut seen = HashSet::new();
                let mut out = Vec::with_capacity(fields.len());
                for f in fields {
                    if !seen.insert(f.name.node.clone()) {
                        self.diags.error(
                            "E_DUPLICATE_FIELD",
                            format!("duplicate field `{}` in nominal record", f.name.node),
                            f.name.span,
                        );
                        continue;
                    }
                    let rf = self.resolve_record_type_field(f);
                    out.push((f.name.node.clone(), rf));
                }
                NominalBodyKind::Record(out)
            }
            ast::TypeExprKind::Variant { arms, tail } => {
                if tail.is_some() {
                    self.diags.error(
                        "E_OPEN_NOMINAL_ADT",
                        "nominal ADT declarations must be closed (cannot have `..r` row tail)",
                        te.span,
                    );
                }
                let mut map = BTreeMap::new();
                for arm in arms {
                    let ps: Vec<Ty> = arm
                        .payload
                        .iter()
                        .map(|p| self.resolve_type_expr(p))
                        .collect();
                    if map.insert(arm.tag.clone(), ps).is_some() {
                        self.diags.error(
                            "E_DUPLICATE_TAG",
                            format!("duplicate variant tag `#{}` in nominal ADT", arm.tag),
                            arm.span,
                        );
                    }
                }
                NominalBodyKind::Adt(map)
            }
            _ => NominalBodyKind::Newtype(self.resolve_type_expr(te)),
        }
    }

    fn resolve_record_type_field(&mut self, f: &ast::RecordTypeField) -> RecordFieldTy {
        // Syntactic `field?: T?` is ALWAYS a compile-time redundancy error (`LANGUAGE.md §3.3`)!
        // Generic `type Node[T] = { val?: T }` instantiated with `T = Int?` flattens silently.
        if f.optional && matches!(f.ty.kind, ast::TypeExprKind::Nullable(_)) {
            self.diags.error(
                "E_REDUNDANT_OPTIONAL_NULLABLE",
                format!(
                    "redundant nullable type on optional field `{}`: write `{}: T?` (required nullable) or `{}?: T` (optional), not `{}?: T?`",
                    f.name.node, f.name.node, f.name.node, f.name.node
                ),
                f.span,
            );
        }
        let resolved = self.resolve_type_expr(&f.ty);
        if f.optional {
            if !matches!(f.ty.kind, ast::TypeExprKind::Nullable(_))
                && !self.is_type_param_expr(&f.ty)
                && matches!(
                    self.subst.resolve(&resolved),
                    Ty::Nullable(_) | Ty::Concrete(HirType::Nullable(_))
                )
            {
                self.diags.error(
                    "E_REDUNDANT_OPTIONAL_NULLABLE",
                    format!(
                        "redundant nullable type on optional field `{}` (already nullable via `?`)",
                        f.name.node
                    ),
                    f.span,
                );
            }
            RecordFieldTy {
                ty: Ty::nullable(resolved),
                optional: true,
            }
        } else {
            RecordFieldTy {
                ty: resolved,
                optional: false,
            }
        }
    }

    fn is_type_param_expr(&self, te: &ast::TypeExpr) -> bool {
        matches!(
            &te.kind,
            ast::TypeExprKind::Named { path, args }
                if path.len() == 1 && args.is_empty() && self.type_param_scope.type_vars.contains_key(&path[0])
        )
    }

    /// Resolves an AST `ConstExpr` (from `[T; N + 1]`, `[0; N]`, or `Matrix[Int, R, C]`) into a
    /// simplified `ConstDim`, evaluating `const` items and emitting `E_CONST_EVAL` on overflow/underflow.
    pub(crate) fn resolve_const_dim_ast(&mut self, ce: &ast::ConstExpr) -> ConstDim {
        match &ce.kind {
            ast::ConstExprKind::IntLit(v) => {
                if *v > usize::MAX as u128 {
                    self.diags.error(
                        "E_CONST_EVAL",
                        format!("const dimension `{v}` overflows `usize`"),
                        ce.span,
                    );
                    ConstDim::Concrete(0)
                } else {
                    ConstDim::Concrete(*v as usize)
                }
            }
            ast::ConstExprKind::Path(path) => {
                if path.len() == 1 {
                    if let Some(&cid) = self.type_param_scope.const_vars.get(&path[0]) {
                        return self.subst.resolve_const_dim_lossy(&ConstDim::Var(cid));
                    }
                }
                if let Some((cty, cval, _)) = self.resolve_const_path(path, ce.span) {
                    match cval {
                        HirConstVal::Uint(v) if v <= usize::MAX as u128 => {
                            return ConstDim::Concrete(v as usize);
                        }
                        HirConstVal::Int(v) if v >= 0 && (v as u128) <= usize::MAX as u128 => {
                            return ConstDim::Concrete(v as usize);
                        }
                        _ => {
                            self.diags.error(
                                "E_CONST_EVAL",
                                format!(
                                    "const `{}` of type `{}` is not a valid non-negative `usize` dimension",
                                    path.join("::"),
                                    self.subst.format_ty(&cty)
                                ),
                                ce.span,
                            );
                            return ConstDim::Concrete(0);
                        }
                    }
                }
                self.diags.error(
                    "E_CONST_EVAL",
                    format!(
                        "unknown const generic parameter or constant `{}`",
                        path.join("::")
                    ),
                    ce.span,
                );
                ConstDim::Concrete(0)
            }
            ast::ConstExprKind::Unary {
                op: UnaryOp::Neg, ..
            } => {
                self.diags.error(
                    "E_CONST_EVAL",
                    "negative value is not valid in `usize` const dimension expression",
                    ce.span,
                );
                ConstDim::Concrete(0)
            }
            ast::ConstExprKind::Unary {
                op: UnaryOp::Not, ..
            } => {
                self.diags.error(
                    "E_CONST_EVAL",
                    "`!` is not valid in `usize` const dimension expression",
                    ce.span,
                );
                ConstDim::Concrete(0)
            }
            ast::ConstExprKind::Binary { op, lhs, rhs } => {
                let l = self.resolve_const_dim_ast(lhs);
                let r = self.resolve_const_dim_ast(rhs);
                let raw = match op {
                    BinaryOp::Add => ConstDim::Add(Box::new(l), Box::new(r)),
                    BinaryOp::Sub => ConstDim::Sub(Box::new(l), Box::new(r)),
                    BinaryOp::Mul => ConstDim::Mul(Box::new(l), Box::new(r)),
                    BinaryOp::Div => ConstDim::Div(Box::new(l), Box::new(r)),
                    BinaryOp::Rem => ConstDim::Mod(Box::new(l), Box::new(r)),
                    _ => {
                        self.diags.error(
                            "E_CONST_EVAL",
                            "unsupported operator in `usize` const dimension expression",
                            ce.span,
                        );
                        return ConstDim::Concrete(0);
                    }
                };
                match raw.resolve_and_simplify(&self.subst.const_bindings) {
                    Ok(s) => s,
                    Err(msg) => {
                        self.diags.error("E_CONST_EVAL", msg, ce.span);
                        ConstDim::Concrete(0)
                    }
                }
            }
        }
    }

    fn ensure_const_evaluated(
        &mut self,
        mod_id: ModuleId,
        name: &str,
        span: Span,
    ) -> Option<ConstEntry> {
        let key = (mod_id, name.to_string());
        if let Some(entry) = self.consts_by_mod_name.get(&key) {
            return Some(entry.clone());
        }
        match self.const_eval_state.get(&key).copied() {
            Some(ConstEvalState::InProgress) => {
                self.diags.error(
                    "E_CONST_EVAL",
                    format!("cyclic dependency while evaluating const `{name}`"),
                    span,
                );
                return None;
            }
            Some(ConstEvalState::Done) => return self.consts_by_mod_name.get(&key).cloned(),
            None => {}
        }
        let cd = self.const_asts_by_mod_name.get(&key)?.clone();
        self.const_eval_state
            .insert(key.clone(), ConstEvalState::InProgress);
        let saved_mod = self.cur_module_id;
        let saved_tp = self.type_param_scope.clone();
        self.cur_module_id = mod_id;
        self.type_param_scope = TypeParamScope::default();

        let ty = self.resolve_type_expr(&cd.ty);
        let resolved_ty = self.subst.resolve(&ty);
        let val_opt = self.eval_const_expr(&cd.value, &resolved_ty);

        self.cur_module_id = saved_mod;
        self.type_param_scope = saved_tp;
        self.const_eval_state
            .insert(key.clone(), ConstEvalState::Done);

        if let Some(val) = val_opt {
            let needs_rodata = !matches!(
                val,
                HirConstVal::Int(_)
                    | HirConstVal::Uint(_)
                    | HirConstVal::Float(_)
                    | HirConstVal::Bool(_)
                    | HirConstVal::Char(_)
                    | HirConstVal::Unit
            );
            let rodata_id = if needs_rodata {
                let id = self.rodata_consts.len();
                let full_name = format!("{}_{}", self.module_names[mod_id.0 as usize], name);
                self.rodata_consts
                    .push((full_name, resolved_ty.clone(), val.clone()));
                Some(id)
            } else {
                None
            };
            let entry = ConstEntry {
                module_id: mod_id,
                name: name.to_string(),
                is_pub: cd.is_pub,
                ty: resolved_ty,
                value: val,
                rodata_id,
                span: cd.span,
            };
            self.consts_by_mod_name.insert(key, entry.clone());
            Some(entry)
        } else {
            None
        }
    }

    fn eval_const_expr(&mut self, expr: &ast::Expr, expected: &Ty) -> Option<HirConstVal> {
        let res_ty = self.subst.resolve(expected);
        // Handle `T -> T?` wrapping for const expressions
        if let Ty::Nullable(inner) = &res_ty {
            if matches!(expr.kind, ast::ExprKind::NullLit) {
                return Some(HirConstVal::Null);
            }
            let inner_v = self.eval_const_expr(expr, inner)?;
            return Some(HirConstVal::Some(Box::new(inner_v)));
        }
        if let Ty::Concrete(HirType::Nullable(inner)) = &res_ty {
            if matches!(expr.kind, ast::ExprKind::NullLit) {
                return Some(HirConstVal::Null);
            }
            let inner_v = self.eval_const_expr(expr, &Ty::Concrete((**inner).clone()))?;
            return Some(HirConstVal::Some(Box::new(inner_v)));
        }

        match &expr.kind {
            ast::ExprKind::UnitLit => {
                if matches!(res_ty, Ty::Concrete(HirType::Unit) | Ty::Var(_)) {
                    Some(HirConstVal::Unit)
                } else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "`()` does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    None
                }
            }
            ast::ExprKind::NullLit => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "`null` does not match non-nullable const type `{}`",
                        self.subst.format_ty(&res_ty)
                    ),
                    expr.span,
                );
                None
            }
            ast::ExprKind::IntLit(v) => match res_ty {
                Ty::Concrete(HirType::Int(k)) if !k.is_signed() => {
                    if let Err(msg) = const_eval::check_unsigned_range(*v, k) {
                        self.diags.error("E_CONST_EVAL", msg, expr.span);
                        return None;
                    }
                    Some(HirConstVal::Uint(*v))
                }
                Ty::Concrete(HirType::Int(k)) => {
                    if *v > i128::MAX as u128 {
                        self.diags.error(
                            "E_CONST_EVAL",
                            format!("const integer `{v}` out of range for `{k}`"),
                            expr.span,
                        );
                        return None;
                    }
                    let sv = *v as i128;
                    if let Err(msg) = const_eval::check_signed_range(sv, k) {
                        self.diags.error("E_CONST_EVAL", msg, expr.span);
                        return None;
                    }
                    Some(HirConstVal::Int(sv))
                }
                Ty::Concrete(HirType::Float(_)) => Some(HirConstVal::Float(*v as f64)),
                _ => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "integer literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    None
                }
            },
            ast::ExprKind::FloatLit(v) => match res_ty {
                Ty::Concrete(HirType::Float(_)) => Some(HirConstVal::Float(*v)),
                _ => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "float literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    None
                }
            },
            ast::ExprKind::BoolLit(b) => match res_ty {
                Ty::Concrete(HirType::Bool) => Some(HirConstVal::Bool(*b)),
                _ => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "boolean literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    None
                }
            },
            ast::ExprKind::CharLit(c) => match res_ty {
                Ty::Concrete(HirType::Char) => Some(HirConstVal::Char(*c)),
                _ => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "char literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    None
                }
            },
            ast::ExprKind::StrLit(s) => match res_ty {
                Ty::Concrete(HirType::Str) => Some(HirConstVal::Str(s.clone())),
                _ => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "string literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    None
                }
            },
            ast::ExprKind::BytesLit(b) => match res_ty {
                Ty::DynArray(ref inner)
                    if matches!(self.subst.resolve(inner), Ty::Concrete(HirType::Int(IntKind::U8))) =>
                {
                    Some(HirConstVal::Bytes(b.clone()))
                }
                _ => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "bytes literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    None
                }
            },
            ast::ExprKind::TypeRef { path, .. } | ast::ExprKind::Path(path) => {
                if let Some((cty, cval, _)) = self.resolve_const_path(path, expr.span) {
                    if self.subst.resolve(&cty) != res_ty {
                        // Allow lossless widening between int/float consts
                        if let (
                            Ty::Concrete(HirType::Int(src_k)),
                            Ty::Concrete(HirType::Int(dst_k)),
                        ) = (self.subst.resolve(&cty), &res_ty)
                        {
                            if can_widen(&HirType::Int(src_k), &HirType::Int(*dst_k)) {
                                return match cval {
                                    HirConstVal::Int(v) => Some(if dst_k.is_signed() {
                                        HirConstVal::Int(v)
                                    } else {
                                        HirConstVal::Uint(v as u128)
                                    }),
                                    HirConstVal::Uint(v) => Some(if dst_k.is_signed() {
                                        HirConstVal::Int(v as i128)
                                    } else {
                                        HirConstVal::Uint(v)
                                    }),
                                    other => Some(other),
                                };
                            }
                        }
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "const `{}` has type `{}`, expected `{}`",
                                path.join("::"),
                                self.subst.format_ty(&cty),
                                self.subst.format_ty(&res_ty)
                            ),
                            expr.span,
                        );
                        return None;
                    }
                    Some(cval)
                } else {
                    self.diags.error(
                        "E_CONST_EVAL",
                        format!("unknown constant `{}`", path.join("::")),
                        expr.span,
                    );
                    None
                }
            }
            ast::ExprKind::Ident(name) => {
                if let Some((cty, cval, _)) = self.resolve_const_path(&[name.clone()], expr.span) {
                    if self.subst.resolve(&cty) != res_ty {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "const `{name}` has type `{}`, expected `{}`",
                                self.subst.format_ty(&cty),
                                self.subst.format_ty(&res_ty)
                            ),
                            expr.span,
                        );
                        return None;
                    }
                    Some(cval)
                } else {
                    self.diags.error(
                        "E_CONST_EVAL",
                        format!("unknown constant `{name}` in const initializer"),
                        expr.span,
                    );
                    None
                }
            }
            ast::ExprKind::FieldAccess { receiver, field } => {
                // `mod.CONST`
                if let ast::ExprKind::Ident(m) = &receiver.kind
                    && let Some((cty, cval, _)) =
                        self.resolve_const_path(&[m.clone(), field.node.clone()], expr.span)
                {
                    if self.subst.resolve(&cty) != res_ty {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "const `{m}.{}` has type `{}`, expected `{}`",
                                field.node,
                                self.subst.format_ty(&cty),
                                self.subst.format_ty(&res_ty)
                            ),
                            expr.span,
                        );
                        return None;
                    }
                    return Some(cval);
                }
                self.diags.error(
                    "E_CONST_EVAL",
                    "unsupported field access in const initializer",
                    expr.span,
                );
                None
            }
            ast::ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                if let ast::ExprKind::IntLit(v) = inner.kind {
                    if let Ty::Concrete(HirType::Int(k)) = res_ty {
                        if !k.is_signed() {
                            self.diags.error(
                                "E_CONST_EVAL",
                                format!("cannot negate unsigned const type `{k}`"),
                                expr.span,
                            );
                            return None;
                        }
                        let max_neg_mag = k.min_signed().unsigned_abs();
                        if v > max_neg_mag {
                            self.diags.error(
                                "E_CONST_EVAL",
                                format!("const integer `-{v}` out of range for `{k}`"),
                                expr.span,
                            );
                            return None;
                        }
                        let sv = if v == max_neg_mag {
                            k.min_signed()
                        } else {
                            -(v as i128)
                        };
                        return Some(HirConstVal::Int(sv));
                    }
                }
                let iv = self.eval_const_expr(inner, &res_ty)?;
                match (iv, res_ty) {
                    (HirConstVal::Int(v), Ty::Concrete(HirType::Int(k))) => {
                        let Some(neg) = v.checked_neg() else {
                            self.diags.error("E_CONST_EVAL", "const negation overflow", expr.span);
                            return None;
                        };
                        if let Err(msg) = const_eval::check_signed_range(neg, k) {
                            self.diags.error("E_CONST_EVAL", msg, expr.span);
                            return None;
                        }
                        Some(HirConstVal::Int(neg))
                    }
                    (HirConstVal::Float(v), Ty::Concrete(HirType::Float(_))) => {
                        Some(HirConstVal::Float(-v))
                    }
                    _ => {
                        self.diags.error(
                            "E_CONST_EVAL",
                            "unsupported const unary `-` expression",
                            expr.span,
                        );
                        None
                    }
                }
            }
            ast::ExprKind::Unary {
                op: UnaryOp::Not,
                expr: inner,
            } => match self.eval_const_expr(inner, &Ty::bool())? {
                HirConstVal::Bool(b) => Some(HirConstVal::Bool(!b)),
                _ => None,
            },
            ast::ExprKind::Binary { op, lhs, rhs } => match op {
                BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                    match res_ty {
                        Ty::Concrete(HirType::Int(k)) => {
                            let lv = self.eval_const_expr(lhs, &res_ty)?;
                            let rv = self.eval_const_expr(rhs, &res_ty)?;
                            match const_eval::eval_const_int_binop(*op, &lv, &rv, k) {
                                Ok(v) => Some(v),
                                Err(msg) => {
                                    self.diags.error("E_CONST_EVAL", msg, expr.span);
                                    None
                                }
                            }
                        }
                        Ty::Concrete(HirType::Float(_)) => {
                            let (HirConstVal::Float(a), HirConstVal::Float(b)) = (
                                self.eval_const_expr(lhs, &res_ty)?,
                                self.eval_const_expr(rhs, &res_ty)?,
                            ) else {
                                return None;
                            };
                            let r = match op {
                                BinaryOp::Add => a + b,
                                BinaryOp::Sub => a - b,
                                BinaryOp::Mul => a * b,
                                BinaryOp::Div => a / b,
                                BinaryOp::Rem => a % b,
                                _ => unreachable!(),
                            };
                            Some(HirConstVal::Float(r))
                        }
                        Ty::Concrete(HirType::Str) if *op == BinaryOp::Add => {
                            let (HirConstVal::Str(a), HirConstVal::Str(b)) = (
                                self.eval_const_expr(lhs, &res_ty)?,
                                self.eval_const_expr(rhs, &res_ty)?,
                            ) else {
                                return None;
                            };
                            Some(HirConstVal::Str(format!("{a}{b}")))
                        }
                        _ => {
                            self.diags.error(
                                "E_CONST_EVAL",
                                "unsupported binary operator in const expression",
                                expr.span,
                            );
                            None
                        }
                    }
                }
                BinaryOp::And | BinaryOp::Or => {
                    let (HirConstVal::Bool(a), HirConstVal::Bool(b)) = (
                        self.eval_const_expr(lhs, &Ty::bool())?,
                        self.eval_const_expr(rhs, &Ty::bool())?,
                    ) else {
                        return None;
                    };
                    Some(HirConstVal::Bool(if *op == BinaryOp::And {
                        a && b
                    } else {
                        a || b
                    }))
                }
                _ => {
                    self.diags.error(
                        "E_CONST_EVAL",
                        "unsupported binary operator in const expression",
                        expr.span,
                    );
                    None
                }
            },
            ast::ExprKind::ArrayLit(elems) => {
                let Ty::Array(elem_ty, dim) = res_ty else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "array literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    return None;
                };
                if let ConstDim::Concrete(n) = dim
                    && elems.len() != n
                {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "const array length mismatch: expected {n} elements, found {}",
                            elems.len()
                        ),
                        expr.span,
                    );
                    return None;
                }
                let mut vals = Vec::with_capacity(elems.len());
                for e in elems {
                    vals.push(self.eval_const_expr(e, &elem_ty)?);
                }
                Some(HirConstVal::Array(vals))
            }
            ast::ExprKind::ArrayRepeat { elem, count } => {
                let Ty::Array(elem_ty, dim) = res_ty else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "array repeat literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    return None;
                };
                let cdim = self.resolve_const_dim_ast(count);
                let ConstDim::Concrete(cnt) = cdim else {
                    self.diags.error(
                        "E_CONST_EVAL",
                        "const array repeat count must evaluate to a concrete `usize`",
                        count.span,
                    );
                    return None;
                };
                if let ConstDim::Concrete(n) = dim
                    && cnt != n
                {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("const array length mismatch: expected {n}, found {cnt}"),
                        expr.span,
                    );
                    return None;
                }
                let ev = self.eval_const_expr(elem, &elem_ty)?;
                Some(HirConstVal::Array(vec![ev; cnt]))
            }
            ast::ExprKind::TupleLit(elems) => {
                let Ty::Tuple(etys) = res_ty else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "tuple literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    return None;
                };
                if elems.len() != etys.len() {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "const tuple arity mismatch: expected {}, found {}",
                            etys.len(),
                            elems.len()
                        ),
                        expr.span,
                    );
                    return None;
                }
                let mut vals = Vec::with_capacity(elems.len());
                for (e, t) in elems.iter().zip(etys.iter()) {
                    vals.push(self.eval_const_expr(e, t)?);
                }
                Some(HirConstVal::Tuple(vals))
            }
            ast::ExprKind::RecordLit { base: None, fields } => {
                let Ty::Record {
                    fields: exp_fields,
                    tail: None,
                } = res_ty
                else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "record literal does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    return None;
                };
                let mut by_name: HashMap<String, HirConstVal> = HashMap::new();
                for f in fields {
                    let Some(rf) = exp_fields.get(&f.name.node) else {
                        self.diags.error(
                            "E_UNKNOWN_FIELD",
                            format!("unknown field `{}` in const record literal", f.name.node),
                            f.name.span,
                        );
                        return None;
                    };
                    let v = self.eval_const_expr(&f.value, &rf.ty)?;
                    by_name.insert(f.name.node.clone(), v);
                }
                let mut ordered = Vec::with_capacity(exp_fields.len());
                for (fname, rf) in &exp_fields {
                    if let Some(v) = by_name.remove(fname) {
                        ordered.push((fname.clone(), v));
                    } else if rf.optional {
                        ordered.push((fname.clone(), HirConstVal::Null));
                    } else {
                        self.diags.error(
                            "E_MISSING_FIELD",
                            format!("missing field `{fname}` in const record literal"),
                            expr.span,
                        );
                        return None;
                    }
                }
                Some(HirConstVal::Record(ordered))
            }
            ast::ExprKind::NominalRecordLit {
                path,
                base: None,
                fields,
                ..
            } => {
                let Ty::Nominal {
                    def_id,
                    args,
                    const_args,
                } = res_ty
                else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "nominal record literal `{}` does not match const type `{}`",
                            path.join("::"),
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    return None;
                };
                let Some(lit_def) = self.lookup_nominal_path(path, expr.span) else {
                    return None;
                };
                if lit_def != def_id {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "nominal record `{}` does not match expected type `{}`",
                            path.join("::"),
                            self.nominal_defs[def_id.0 as usize].name
                        ),
                        expr.span,
                    );
                    return None;
                }
                if !self.check_nominal_internals_accessible(def_id, expr.span, "construct") {
                    return None;
                }
                let NominalBodyKind::Record(nom_fields) =
                    self.instantiate_nominal_body(def_id, &args, &const_args)
                else {
                    return None;
                };
                let mut by_name: HashMap<String, HirConstVal> = HashMap::new();
                for f in fields {
                    let Some((_, rf)) = nom_fields.iter().find(|(n, _)| n == &f.name.node) else {
                        self.diags.error(
                            "E_UNKNOWN_FIELD",
                            format!("unknown field `{}` in const nominal record", f.name.node),
                            f.name.span,
                        );
                        return None;
                    };
                    let v = self.eval_const_expr(&f.value, &rf.ty)?;
                    by_name.insert(f.name.node.clone(), v);
                }
                let mut ordered = Vec::with_capacity(nom_fields.len());
                for (fname, rf) in &nom_fields {
                    if let Some(v) = by_name.remove(fname) {
                        ordered.push((fname.clone(), v));
                    } else if rf.optional {
                        ordered.push((fname.clone(), HirConstVal::Null));
                    } else {
                        self.diags.error(
                            "E_MISSING_FIELD",
                            format!("missing field `{fname}` in const nominal record"),
                            expr.span,
                        );
                        return None;
                    }
                }
                Some(HirConstVal::Record(ordered))
            }
            ast::ExprKind::Call { callee, args, .. } => {
                // Nominal newtype/ADT const constructor: `UserId(42)`, `Shape(#Circle(1.0))`
                if let ast::ExprKind::TypeRef { path, .. } = &callee.kind
                    && let Ty::Nominal {
                        def_id,
                        args: targs,
                        const_args,
                    } = res_ty
                    && self.lookup_nominal_path(path, expr.span) == Some(def_id)
                    && args.len() == 1
                {
                    if !self.check_nominal_internals_accessible(def_id, expr.span, "construct") {
                        return None;
                    }
                    let inner_ty = match self.instantiate_nominal_body(def_id, &targs, &const_args)
                    {
                        NominalBodyKind::Newtype(t) => t,
                        NominalBodyKind::Adt(arms) => Ty::Variant {
                            arms,
                            open_var: None,
                        },
                        NominalBodyKind::Record(_) => return None,
                    };
                    return self.eval_const_expr(&args[0].expr, &inner_ty);
                }
                self.diags.error(
                    "E_CONST_EVAL",
                    "function calls are not allowed in `const` initializers",
                    expr.span,
                );
                None
            }
            ast::ExprKind::Tag { name, args } => {
                let Ty::Variant { arms, .. } = res_ty else {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "variant `#{name}` does not match const type `{}`",
                            self.subst.format_ty(&res_ty)
                        ),
                        expr.span,
                    );
                    return None;
                };
                let Some(payload_tys) = arms.get(name) else {
                    self.diags.error(
                        "E_UNKNOWN_TAG",
                        format!("variant const type has no tag `#{name}`"),
                        expr.span,
                    );
                    return None;
                };
                if args.len() != payload_tys.len() {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!(
                            "tag `#{name}` expects {} payload(s), found {}",
                            payload_tys.len(),
                            args.len()
                        ),
                        expr.span,
                    );
                    return None;
                }
                let mut payloads = Vec::with_capacity(args.len());
                for (a, t) in args.iter().zip(payload_tys.iter()) {
                    payloads.push(self.eval_const_expr(a, t)?);
                }
                Some(HirConstVal::Variant {
                    tag: name.clone(),
                    payloads,
                })
            }
            _ => {
                self.diags.error(
                    "E_CONST_EVAL",
                    "expression cannot be evaluated at compile time in `const` initializer",
                    expr.span,
                );
                None
            }
        }
    }

    pub(crate) fn resolve_const_path(
        &mut self,
        path: &[String],
        span: Span,
    ) -> Option<(Ty, HirConstVal, Option<usize>)> {
        if path.len() == 1 {
            let name = &path[0];
            if self
                .const_asts_by_mod_name
                .contains_key(&(self.cur_module_id, name.clone()))
            {
                let entry = self.ensure_const_evaluated(self.cur_module_id, name, span)?;
                return Some((entry.ty, entry.value, entry.rodata_id));
            }
            if let Some(ResolvedImport::Const(src_mod, orig)) = self.imported_items
                [self.cur_module_id.0 as usize]
                .get(name)
                .cloned()
            {
                let entry = self.ensure_const_evaluated(src_mod, &orig, span)?;
                return Some((entry.ty, entry.value, entry.rodata_id));
            }
            None
        } else {
            let mod_key = path[..path.len() - 1].join("::");
            let item = path.last().unwrap();
            let src_mod = self.resolve_module_prefix(&mod_key)?;
            // Check direct or re-exported const
            if let Some(ResolvedImport::Const(orig_mod, orig_name)) =
                self.module_exports[src_mod.0 as usize].get(item).cloned()
            {
                let entry = self.ensure_const_evaluated(orig_mod, &orig_name, span)?;
                return Some((entry.ty, entry.value, entry.rodata_id));
            }
            if self
                .const_asts_by_mod_name
                .contains_key(&(src_mod, item.clone()))
            {
                let entry = self.ensure_const_evaluated(src_mod, item, span)?;
                if !entry.is_pub && src_mod != self.cur_module_id {
                    self.diags.error(
                        "E_PRIVATE_ITEM",
                        format!(
                            "const `{item}` is private to module `{}`",
                            self.module_names[src_mod.0 as usize]
                        ),
                        span,
                    );
                }
                return Some((entry.ty, entry.value, entry.rodata_id));
            }
            None
        }
    }

    fn resolve_module_prefix(&self, mod_key: &str) -> Option<ModuleId> {
        self.resolve_module_prefix_in(self.cur_module_id, mod_key)
    }

    fn resolve_module_prefix_in(&self, in_mod: ModuleId, mod_key: &str) -> Option<ModuleId> {
        if let Some(full) = self.imported_modules[in_mod.0 as usize].get(mod_key) {
            let joined = full.join("::");
            if let Some(&id) = self.mod_by_name.get(&joined) {
                return Some(id);
            }
        }
        if let Some(&id) = self.mod_by_name.get(mod_key) {
            return Some(id);
        }
        let parts: Vec<String> = mod_key.split("::").map(|s| s.to_string()).collect();
        if parts.len() >= 2
            && let Some(full) = self.imported_modules[in_mod.0 as usize].get(&parts[0])
        {
            let mut combined = full.clone();
            combined.extend_from_slice(&parts[1..]);
            if let Some(id) = self.resolve_module_path_via_exports(&combined) {
                return Some(id);
            }
        }
        self.resolve_module_path_via_exports(&parts)
    }

    fn lookup_nominal_path_readonly(&self, in_mod: ModuleId, path: &[String]) -> Option<NominalDefId> {
        if path.len() == 1 {
            let name = &path[0];
            if let Some(&id) = self.nominal_by_mod_name.get(&(in_mod, name.clone())) {
                return Some(id);
            }
            if let Some(ResolvedImport::Nominal(id)) =
                self.imported_items[in_mod.0 as usize].get(name)
            {
                return Some(*id);
            }
            None
        } else {
            let mod_key = path[..path.len() - 1].join("::");
            let item = path.last().unwrap();
            let src_mod = self.resolve_module_prefix_in(in_mod, &mod_key)?;
            if let Some(ResolvedImport::Nominal(id)) =
                self.module_exports[src_mod.0 as usize].get(item)
            {
                return Some(*id);
            }
            self.nominal_by_mod_name
                .get(&(src_mod, item.clone()))
                .copied()
        }
    }

    pub(crate) fn lookup_nominal_path(&mut self, path: &[String], span: Span) -> Option<NominalDefId> {
        if path.len() == 1 {
            let name = &path[0];
            if let Some(&id) = self.nominal_by_mod_name.get(&(self.cur_module_id, name.clone())) {
                return Some(id);
            }
            if let Some(ResolvedImport::Nominal(id)) = self.imported_items
                [self.cur_module_id.0 as usize]
                .get(name)
                .cloned()
            {
                return Some(id);
            }
            None
        } else {
            let mod_key = path[..path.len() - 1].join("::");
            let item = path.last().unwrap();
            let src_mod = self.resolve_module_prefix(&mod_key)?;
            if let Some(ResolvedImport::Nominal(id)) =
                self.module_exports[src_mod.0 as usize].get(item).cloned()
            {
                return Some(id);
            }
            let &id = self.nominal_by_mod_name.get(&(src_mod, item.clone()))?;
            if !self.nominal_defs[id.0 as usize].is_pub && src_mod != self.cur_module_id {
                self.diags.error(
                    "E_PRIVATE_ITEM",
                    format!(
                        "type `{item}` is private to module `{}`",
                        self.module_names[src_mod.0 as usize]
                    ),
                    span,
                );
            }
            Some(id)
        }
    }

    fn lookup_alias_path(&mut self, path: &[String], span: Span) -> Option<(ModuleId, String)> {
        if path.len() == 1 {
            let name = &path[0];
            if self.aliases_by_mod_name.contains_key(&(self.cur_module_id, name.clone())) {
                return Some((self.cur_module_id, name.clone()));
            }
            if let Some(ResolvedImport::Alias(src_mod, orig)) = self.imported_items
                [self.cur_module_id.0 as usize]
                .get(name)
                .cloned()
            {
                return Some((src_mod, orig));
            }
            None
        } else {
            let mod_key = path[..path.len() - 1].join("::");
            let item = path.last().unwrap();
            let src_mod = self.resolve_module_prefix(&mod_key)?;
            if let Some(ResolvedImport::Alias(orig_mod, orig_name)) =
                self.module_exports[src_mod.0 as usize].get(item).cloned()
            {
                return Some((orig_mod, orig_name));
            }
            let entry = self.aliases_by_mod_name.get(&(src_mod, item.clone()))?;
            if !entry.is_pub && src_mod != self.cur_module_id {
                self.diags.error(
                    "E_PRIVATE_ITEM",
                    format!(
                        "alias `{item}` is private to module `{}`",
                        self.module_names[src_mod.0 as usize]
                    ),
                    span,
                );
            }
            Some((src_mod, item.clone()))
        }
    }

    fn expand_alias(
        &mut self,
        mod_id: ModuleId,
        name: &str,
        args: &[Ty],
        const_args: &[ConstDim],
        span: Span,
    ) -> Ty {
        let key = (mod_id, name.to_string());
        if self.alias_expanding.contains(&key) {
            self.diags.error(
                "E_CYCLIC_ALIAS",
                format!("cyclic type alias `{name}` cannot be expanded"),
                span,
            );
            return self.subst.fresh_var();
        }
        let entry = self.aliases_by_mod_name[&key].clone();
        let expected_types: Vec<String> = entry
            .decl
            .type_params
            .iter()
            .filter_map(|tp| match tp {
                ast::TypeParam::Type { name, .. } => Some(name.node.clone()),
                _ => None,
            })
            .collect();
        let expected_consts: Vec<String> = entry
            .decl
            .type_params
            .iter()
            .filter_map(|tp| match tp {
                ast::TypeParam::Const { name, .. } => Some(name.node.clone()),
                _ => None,
            })
            .collect();
        if args.len() != expected_types.len() || const_args.len() != expected_consts.len() {
            self.diags.error(
                "E_TYPE_ARITY",
                format!(
                    "alias `{name}` expects {} generic argument(s), found {}",
                    expected_types.len() + expected_consts.len(),
                    args.len() + const_args.len()
                ),
                span,
            );
            return self.subst.fresh_var();
        }

        self.alias_expanding.push(key);
        let saved_mod = self.cur_module_id;
        let saved_tp = self.type_param_scope.clone();
        self.cur_module_id = mod_id;
        let mut inner_tp = TypeParamScope::default();
        let mut tv_map = HashMap::new();
        for (pname, arg_ty) in expected_types.iter().zip(args.iter()) {
            let vid = self.subst.fresh_var_id();
            inner_tp.type_vars.insert(pname.clone(), vid);
            tv_map.insert(vid, arg_ty.clone());
        }
        let mut cv_map = HashMap::new();
        for (cname, cdim) in expected_consts.iter().zip(const_args.iter()) {
            let cid = self.subst.fresh_var_id();
            inner_tp.const_vars.insert(cname.clone(), cid);
            cv_map.insert(cid, cdim.clone());
        }
        self.type_param_scope = inner_tp;
        let body_ty = self.resolve_type_expr(&entry.decl.body);
        self.type_param_scope = saved_tp;
        self.cur_module_id = saved_mod;
        self.alias_expanding.pop();

        self.apply_scheme_subst(
            &body_ty,
            &tv_map,
            &cv_map,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        )
    }

    pub(crate) fn instantiate_nominal_body(
        &self,
        def_id: NominalDefId,
        args: &[Ty],
        const_args: &[ConstDim],
    ) -> NominalBodyKind {
        let def = &self.nominal_defs[def_id.0 as usize];
        let mut tv_map = HashMap::new();
        for (&vid, arg) in def.type_param_vars.iter().zip(args.iter()) {
            tv_map.insert(vid, arg.clone());
        }
        let mut cv_map = HashMap::new();
        for (&cid, carg) in def.const_param_vars.iter().zip(const_args.iter()) {
            cv_map.insert(cid, carg.clone());
        }
        let empty_rr = HashMap::new();
        let empty_vr = HashMap::new();
        let empty_er = HashMap::new();
        match &def.body {
            NominalBodyKind::Record(fields) => NominalBodyKind::Record(
                fields
                    .iter()
                    .map(|(n, rf)| {
                        let mut ft = self.apply_scheme_subst(
                            &rf.ty, &tv_map, &cv_map, &empty_rr, &empty_vr, &empty_er,
                        );
                        if rf.optional {
                            ft = Ty::nullable(ft);
                        }
                        (
                            n.clone(),
                            RecordFieldTy {
                                ty: ft,
                                optional: rf.optional,
                            },
                        )
                    })
                    .collect(),
            ),
            NominalBodyKind::Adt(arms) => NominalBodyKind::Adt(
                arms.iter()
                    .map(|(tag, ps)| {
                        (
                            tag.clone(),
                            ps.iter()
                                .map(|p| {
                                    self.apply_scheme_subst(
                                        p, &tv_map, &cv_map, &empty_rr, &empty_vr, &empty_er,
                                    )
                                })
                                .collect(),
                        )
                    })
                    .collect(),
            ),
            NominalBodyKind::Newtype(inner) => NominalBodyKind::Newtype(self.apply_scheme_subst(
                inner, &tv_map, &cv_map, &empty_rr, &empty_vr, &empty_er,
            )),
        }
    }

    /// Checks whether the current module may access internals (fields, constructor, `.inner()`,
    /// pattern destructuring) of nominal type `def_id`.
    pub(crate) fn check_nominal_internals_accessible(
        &mut self,
        def_id: NominalDefId,
        span: Span,
        action: &str,
    ) -> bool {
        let def = &self.nominal_defs[def_id.0 as usize];
        if def.is_opaque && def.module_id != self.cur_module_id {
            self.diags.error(
                "E_OPAQUE_ACCESS",
                format!(
                    "cannot {action} `opaque type {}` outside its defining module `{}`",
                    def.name, self.module_names[def.module_id.0 as usize]
                ),
                span,
            );
            return false;
        }
        true
    }

    /// Checks whether a nominal type may match a row-polymorphic record parameter `{ ..., ..r }`.
    /// Per `LANGUAGE.md §3.3–§3.4`, `opaque type` NEVER matches row-polymorphic parameters.
    pub(crate) fn check_nominal_row_accessible(&mut self, def_id: NominalDefId, span: Span) -> bool {
        let def = &self.nominal_defs[def_id.0 as usize];
        if def.is_opaque {
            self.diags.error(
                "E_OPAQUE_ACCESS",
                format!(
                    "`opaque type {}` cannot match a row-polymorphic record type `{{ ..., ..r }}`",
                    def.name
                ),
                span,
            );
            return false;
        }
        true
    }

    /// Rejects built-in structural `==`/`!=` or `hash` on a foreign `opaque type` (`LANGUAGE.md §3.1`)
    /// unless that opaque type implements the corresponding prelude interface (`Eq` / `Hashable`).
    pub(crate) fn check_not_foreign_opaque_for_op(
        &mut self,
        ty: &Ty,
        span: Span,
        code: &str,
        op_desc: &str,
    ) {
        let iface = match code {
            "E_OPAQUE_EQUALITY" => Some("Eq"),
            "E_OPAQUE_HASH" => Some("Hashable"),
            _ => None,
        };
        if let Some(def_id) = self.find_foreign_opaque_for_iface(ty, iface) {
            let def = &self.nominal_defs[def_id.0 as usize];
            self.diags.error(
                code,
                format!(
                    "cannot {op_desc} `opaque type {}` outside its defining module `{}`",
                    def.name, self.module_names[def.module_id.0 as usize]
                ),
                span,
            );
        }
    }

    /// Rejects `==`/`!=` or `hash` on function/closure types (`LANGUAGE.md §5.2`).
    pub(crate) fn check_not_fn_type_for_op(&mut self, ty: &Ty, span: Span, op_desc: &str) {
        if self.contains_fn_type(ty) {
            self.diags.error(
                "E_TYPE_MISMATCH",
                format!(
                    "cannot {op_desc} function/closure type `{}` (functions do not support equality or hashing)",
                    self.subst.format_ty_with_defs(ty, &self.nominal_defs)
                ),
                span,
            );
        }
    }

    fn contains_fn_type(&self, ty: &Ty) -> bool {
        let mut seen = HashSet::new();
        self.contains_fn_type_inner(ty, &mut seen)
    }

    fn contains_fn_type_inner(&self, ty: &Ty, seen: &mut HashSet<NominalDefId>) -> bool {
        match self.subst.resolve(ty) {
            // Weak equality and hashing inspect identity only, even for recursive targets.
            Ty::Weak(_) => false,
            Ty::Fn { .. } | Ty::Concrete(HirType::Fn { .. }) => true,
            Ty::DynArray(i)
            | Ty::RawVal(i)
            | Ty::Nullable(i)
            | Ty::CheckedOverflow(i)
            | Ty::Array(i, _) => self.contains_fn_type_inner(&i, seen),
            Ty::Tuple(es) => es.iter().any(|e| self.contains_fn_type_inner(e, seen)),
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => {
                if args.iter().any(|a| self.contains_fn_type_inner(a, seen)) {
                    return true;
                }
                if !seen.insert(def_id) {
                    return false;
                }
                let res = match self.instantiate_nominal_body(def_id, &args, &const_args) {
                    NominalBodyKind::Newtype(inner) => self.contains_fn_type_inner(&inner, seen),
                    NominalBodyKind::Record(fs) => fs
                        .iter()
                        .any(|(_, rf)| self.contains_fn_type_inner(&rf.ty, seen)),
                    NominalBodyKind::Adt(arms) => arms
                        .values()
                        .any(|ps| ps.iter().any(|p| self.contains_fn_type_inner(p, seen))),
                };
                seen.remove(&def_id);
                res
            }
            Ty::Record { fields, .. } => fields
                .values()
                .any(|rf| self.contains_fn_type_inner(&rf.ty, seen)),
            Ty::Variant { arms, .. } => arms
                .values()
                .any(|ps| ps.iter().any(|p| self.contains_fn_type_inner(p, seen))),
            _ => false,
        }
    }

    pub(crate) fn find_foreign_opaque_for_iface(
        &self,
        ty: &Ty,
        iface: Option<&str>,
    ) -> Option<NominalDefId> {
        let resolved = self.subst.resolve(ty);
        match resolved {
            Ty::Weak(_) => None,
            Ty::Nominal { def_id, ref args, .. } => {
                let def = &self.nominal_defs[def_id.0 as usize];
                if def.is_opaque && def.module_id != self.cur_module_id {
                    let has_impl = iface.is_some_and(|key| {
                        let tuple = [resolved.clone()];
                        self.interfaces
                            .heads
                            .iter()
                            .any(|h| h.interface == key && self.includes(&h.tuple, &tuple))
                    });
                    if !has_impl {
                        return Some(def_id);
                    }
                }
                for a in args {
                    if let Some(f) = self.find_foreign_opaque_for_iface(a, iface) {
                        return Some(f);
                    }
                }
                None
            }
            Ty::DynArray(i)
            | Ty::RawVal(i)
            | Ty::Nullable(i)
            | Ty::CheckedOverflow(i)
            | Ty::Array(i, _) => self.find_foreign_opaque_for_iface(&i, iface),
            Ty::Range(_, Some(e)) => self.find_foreign_opaque_for_iface(&e, iface),
            Ty::Tuple(es) => es
                .iter()
                .find_map(|e| self.find_foreign_opaque_for_iface(e, iface)),
            Ty::Record { fields, .. } => fields
                .values()
                .find_map(|rf| self.find_foreign_opaque_for_iface(&rf.ty, iface)),
            Ty::Variant { arms, .. } => arms
                .values()
                .flat_map(|ps| ps.iter())
                .find_map(|p| self.find_foreign_opaque_for_iface(p, iface)),
            _ => None,
        }
    }

    fn lookup_fn_candidates_in_module(&self, mod_id: ModuleId, name: &str) -> Vec<FnId> {
        let mut out = Vec::new();
        if let Some(ids) = self.fn_by_mod_name.get(&(mod_id, name.to_string())) {
            for &id in ids {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        if let Some(ids) = self.imported_fns[mod_id.0 as usize].get(name) {
            for &id in ids {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        out
    }

    pub(crate) fn lookup_fn_candidates(&self, name: &str) -> Vec<FnId> {
        self.lookup_fn_candidates_in_module(self.cur_module_id, name)
    }

    /// Resolves UFCS method candidates visible for `recv_ty`: local/imported functions
    /// plus `pub` functions defined in the receiver's own nominal defining module.
    pub(crate) fn lookup_fn_candidates_for_receiver(&self, name: &str, recv_ty: &Ty) -> Vec<FnId> {
        let mut out = self.lookup_fn_candidates(name);
        if let Ty::Nominal { def_id, .. } = self.subst.resolve(recv_ty) {
            let owner_mod = self.nominal_defs[def_id.0 as usize].module_id;
            if let Some(ids) = self.fn_by_mod_name.get(&(owner_mod, name.to_string())) {
                for &id in ids {
                    if (owner_mod == self.cur_module_id || self.fn_sigs[id.0 as usize].is_pub)
                        && !out.contains(&id)
                    {
                        out.push(id);
                    }
                }
            }
        }
        out
    }

    fn lookup_module_fns(&mut self, mod_name: &str, fn_name: &str, span: Span) -> Vec<FnId> {
        let Some(src_mod) = self.resolve_module_prefix(mod_name) else {
            return Vec::new();
        };
        if let Some(ResolvedImport::Fns(ids)) =
            self.module_exports[src_mod.0 as usize].get(fn_name).cloned()
        {
            return ids;
        }
        if let Some(ids) = self.fn_by_mod_name.get(&(src_mod, fn_name.to_string())).cloned() {
            if src_mod != self.cur_module_id
                && ids.iter().all(|id| !self.fn_sigs[id.0 as usize].is_pub)
            {
                self.diags.error(
                    "E_PRIVATE_ITEM",
                    format!(
                        "function `{fn_name}` is private to module `{}`",
                        self.module_names[src_mod.0 as usize]
                    ),
                    span,
                );
            }
            return ids;
        }
        Vec::new()
    }

    pub(crate) fn lookup_assoc_fn(
        &mut self,
        def_id: NominalDefId,
        method: &str,
        span: Span,
    ) -> Option<FnId> {
        let &id = self.assoc_fns.get(&(def_id, method.to_string()))?;
        let sig = &self.fn_sigs[id.0 as usize];
        if !sig.is_pub && sig.module_id != self.cur_module_id {
            self.diags.error(
                "E_PRIVATE_ITEM",
                format!(
                    "associated function `{}` is private to module `{}`",
                    sig.display_name, self.module_names[sig.module_id.0 as usize]
                ),
                span,
            );
        }
        Some(id)
    }

    /// Splits a call-site or type-site `&[ast::TypeArg]` into `(type_args, const_args)` matching
    /// `explicit_params` of a nominal type or alias.
    pub(crate) fn split_nominal_type_args(
        &mut self,
        def_id: NominalDefId,
        args: &[ast::TypeArg],
        span: Span,
        allow_empty_infer: bool,
    ) -> (Vec<Ty>, Vec<ConstDim>) {
        let explicit = self.nominal_defs[def_id.0 as usize].explicit_params.clone();
        let non_row: Vec<&GenericParamSpec> = explicit
            .iter()
            .filter(|gp| {
                matches!(
                    gp,
                    GenericParamSpec::Type { .. } | GenericParamSpec::Const { .. }
                )
            })
            .collect();
        if allow_empty_infer && args.is_empty() {
            let mut targs = Vec::new();
            let mut cargs = Vec::new();
            for gp in non_row {
                match gp {
                    GenericParamSpec::Type { .. } => targs.push(self.subst.fresh_var()),
                    GenericParamSpec::Const { .. } => cargs.push(self.subst.fresh_const_var()),
                    _ => {}
                }
            }
            return (targs, cargs);
        }
        if args.len() != non_row.len() {
            self.diags.error(
                "E_TYPE_ARITY",
                format!(
                    "type `{}` expects {} generic argument(s), found {}",
                    self.nominal_defs[def_id.0 as usize].name,
                    non_row.len(),
                    args.len()
                ),
                span,
            );
            let mut targs = Vec::new();
            let mut cargs = Vec::new();
            for gp in non_row {
                match gp {
                    GenericParamSpec::Type { .. } => targs.push(self.subst.fresh_var()),
                    GenericParamSpec::Const { .. } => cargs.push(self.subst.fresh_const_var()),
                    _ => {}
                }
            }
            return (targs, cargs);
        }
        let mut targs = Vec::new();
        let mut cargs = Vec::new();
        for (gp, a) in non_row.iter().zip(args.iter()) {
            match gp {
                GenericParamSpec::Type { .. } => targs.push(self.resolve_type_arg_as_type(a)),
                GenericParamSpec::Const { .. } => cargs.push(self.resolve_type_arg_as_const(a)),
                _ => {}
            }
        }
        (targs, cargs)
    }

    // =========================================================================
    // Type Expression Resolution
    // =========================================================================

    pub(crate) fn resolve_type_expr(&mut self, te: &ast::TypeExpr) -> Ty {
        match &te.kind {
            ast::TypeExprKind::Dyn(bounds) => self.dynamic_type(bounds, te.span),
            ast::TypeExprKind::Unit => Ty::unit(),
            ast::TypeExprKind::Tuple(elems) => {
                Ty::Tuple(elems.iter().map(|e| self.resolve_type_expr(e)).collect())
            }
            ast::TypeExprKind::Array { elem, len } => {
                let elem_ty = self.resolve_type_expr(elem);
                let dim = self.resolve_const_dim_ast(len);
                Ty::Array(Box::new(elem_ty), dim)
            }
            ast::TypeExprKind::Nullable(inner) => {
                let inner_ty = self.resolve_type_expr(inner);
                Ty::nullable(inner_ty)
            }
            ast::TypeExprKind::Record { fields, tail } => {
                let mut map = BTreeMap::new();
                for f in fields {
                    if map.contains_key(&f.name.node) {
                        self.diags.error(
                            "E_DUPLICATE_FIELD",
                            format!("duplicate field `{}` in record type", f.name.node),
                            f.name.span,
                        );
                        continue;
                    }
                    let rf = self.resolve_record_type_field(f);
                    map.insert(f.name.node.clone(), rf);
                }
                let tail_id = tail.as_ref().map(|t| {
                    let existing = self.type_param_scope.record_rows.get(&t.node).copied();
                    let rid = match existing {
                        Some(id) => id,
                        None => {
                            let id = self.subst.fresh_record_row(BTreeSet::new());
                            self.type_param_scope.record_rows.insert(t.node.clone(), id);
                            id
                        }
                    };
                    for fname in map.keys() {
                        let _ = self.subst.add_record_row_lacks(rid, fname.clone());
                    }
                    rid
                });
                Ty::Record {
                    fields: map,
                    tail: tail_id,
                }
            }
            ast::TypeExprKind::Named { path, args } => {
                if path.last().is_some_and(|s| s == "Meta") && args.is_empty() {
                    return meta::meta_ty();
                }
                if path.len() == 2
                    && let Some(&v) = self.type_param_scope.type_vars.get(&path[0])
                {
                    return self.projection(v, &path[1]);
                }
                // 1. Check active generic type parameter (`T`, `U`, ...)
                if path.len() == 1 && args.is_empty() {
                    if let Some(&vid) = self.type_param_scope.type_vars.get(&path[0]) {
                        return Ty::Var(vid);
                    }
                }
                // 2. Check transparent `alias`
                if let Some((amod, aname)) = self.lookup_alias_path(path, te.span) {
                    let alias_params = self.aliases_by_mod_name[&(amod, aname.clone())]
                        .decl
                        .type_params
                        .clone();
                    let mut targs = Vec::new();
                    let mut cargs = Vec::new();
                    let non_row: Vec<&ast::TypeParam> = alias_params
                        .iter()
                        .filter(|p| !matches!(p, ast::TypeParam::Row { .. }))
                        .collect();
                    if args.len() == non_row.len() {
                        for (tp, a) in non_row.iter().zip(args.iter()) {
                            match tp {
                                ast::TypeParam::Type { .. } => {
                                    targs.push(self.resolve_type_arg_as_type(a))
                                }
                                ast::TypeParam::Const { .. } => {
                                    cargs.push(self.resolve_type_arg_as_const(a))
                                }
                                ast::TypeParam::Row { .. } => {}
                            }
                        }
                    } else {
                        for a in args {
                            targs.push(self.resolve_type_arg_as_type(a));
                        }
                    }
                    return self.expand_alias(amod, &aname, &targs, &cargs, te.span);
                }
                // 3. Check nominal `type` / `opaque type`
                if let Some(def_id) = self.lookup_nominal_path(path, te.span) {
                    let (targs, cargs) = self.split_nominal_type_args(def_id, args, te.span, false);
                    return Ty::Nominal {
                        def_id,
                        args: targs,
                        const_args: cargs,
                    };
                }

                // 4. Built-in generic & primitive types
                let name = path.last().map(|s| s.as_str()).unwrap_or("");
                match name {
                    "Array" => {
                        if args.len() != 1 {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                format!("`Array` expects 1 type argument, found {}", args.len()),
                                te.span,
                            );
                            return Ty::DynArray(Box::new(self.subst.fresh_var()));
                        }
                        let elem = self.resolve_type_arg_as_type(&args[0]);
                        return Ty::DynArray(Box::new(elem));
                    }
                    "RawPtr" => {
                        if let [ast::TypeArg::Type(arg)] = args.as_slice()
                            && let ast::TypeExprKind::Named { path, args: inner } = &arg.kind
                            && inner.is_empty()
                        {
                            if let Some(id) = self.lookup_nominal_path(path, arg.span) {
                                let d = &self.nominal_defs[id.0 as usize];
                                return Ty::Concrete(HirType::RawPtr(format!(
                                    "{}::{}",
                                    self.module_names[d.module_id.0 as usize], d.name
                                )));
                            }
                            if matches!(
                                path.last().map(String::as_str),
                                Some(
                                    "Unit"
                                        | "u8"
                                        | "i8"
                                        | "i16"
                                        | "u16"
                                        | "Bool"
                                        | "Char"
                                        | "u128"
                                        | "i128"
                                        | "isize"
                                        | "u32"
                                        | "i32"
                                        | "Int"
                                        | "usize"
                                        | "u64"
                                        | "i64"
                                        | "f32"
                                        | "f64"
                                )
                            ) {
                                return Ty::Concrete(HirType::RawPtr(path.join("::")));
                            }
                        }
                        self.diags.error(
                            "E_RAW_PTR",
                            "RawPtr requires a named concrete target",
                            te.span,
                        );
                        return self.subst.fresh_var();
                    }
                    "File" | "TcpStream" | "TcpListener" | "UdpSocket" | "ChildProcess" => {
                        if !args.is_empty() {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                "OS handles do not take type arguments",
                                te.span,
                            )
                        }
                        let k = match name {
                            "File" => HandleKind::File,
                            "TcpStream" => HandleKind::TcpStream,
                            "TcpListener" => HandleKind::TcpListener,
                            "UdpSocket" => HandleKind::UdpSocket,
                            _ => HandleKind::ChildProcess,
                        };
                        return Ty::Handle(k, Box::new(Ty::unit()), Box::new(Ty::unit()));
                    }
                    "Thread" | "Inbox" | "Reply" => {
                        let kind = match name {
                            "Thread" => HandleKind::Thread,
                            "Inbox" => HandleKind::Inbox,
                            _ => HandleKind::Reply,
                        };
                        let arity = if kind == HandleKind::Thread { 2 } else { 1 };
                        if args.len() != arity {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                format!("{name} expects {arity} type arguments"),
                                te.span,
                            );
                            return self.subst.fresh_var();
                        }
                        let msg = self.resolve_type_arg_as_type(&args[0]);
                        let ret = if arity == 2 {
                            self.resolve_type_arg_as_type(&args[1])
                        } else {
                            Ty::unit()
                        };
                        return Ty::Handle(kind, Box::new(msg), Box::new(ret));
                    }
                    "Weak" => {
                        if args.len() != 1 {
                            self.diags.error(
                                "E_TYPE_ARITY",
                                format!("`Weak` expects 1 type argument, found {}", args.len()),
                                te.span,
                            );
                            return Ty::Weak(Box::new(self.subst.fresh_var()));
                        }
                        let elem = self.resolve_type_arg_as_type(&args[0]);
                        self.check_weak_target(&elem, te.span);
                        return Ty::Weak(Box::new(elem));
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
                        let elem = self.resolve_type_arg_as_type(&args[0]);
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
                            self.resolve_type_arg_as_type(&args[0])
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
            ast::TypeExprKind::Variant { arms, tail } => {
                let mut map: BTreeMap<String, Vec<Ty>> = BTreeMap::new();
                for arm in arms {
                    let ps: Vec<Ty> = arm
                        .payload
                        .iter()
                        .map(|p| self.resolve_type_expr(p))
                        .collect();
                    map.insert(arm.tag.clone(), ps);
                }
                // Preserve Sprint 1 golden `CheckedOverflow` when closed 2-arm `[#Ok(T) | #Overflow]`.
                if tail.is_none()
                    && map.len() == 2
                    && matches!(map.get("Overflow").map(|v| v.as_slice()), Some([]))
                    && let Some([ok_ty]) = map.get("Ok").map(|v| v.as_slice())
                {
                    return Ty::CheckedOverflow(Box::new(ok_ty.clone()));
                }
                let open_var = tail.as_ref().map(|t| {
                    if let Some(&vid) = self.type_param_scope.variant_rows.get(&t.node) {
                        for (tag, ps) in &map {
                            let _ = self.subst.add_open_variant_arm(vid, tag.clone(), ps.clone());
                        }
                        vid
                    } else {
                        let id = self.subst.fresh_var_id();
                        self.subst
                            .variant_rows
                            .insert(id, VariantRowState::Open { arms: map.clone() });
                        self.type_param_scope.variant_rows.insert(t.node.clone(), id);
                        self.explicit_open_variant_rows.insert(id);
                        id
                    }
                });
                Ty::Variant {
                    arms: map,
                    open_var,
                }
            }
            ast::TypeExprKind::Fn {
                inout,
                effect,
                params,
                ret,
            } => {
                let resolved_params: Vec<Ty> =
                    params.iter().map(|p| self.resolve_type_expr(p)).collect();
                let resolved_ret = match ret {
                    Some(r) => self.resolve_type_expr(r),
                    None => Ty::unit(),
                };
                let eff_id = match effect {
                    None => self.subst.fresh_effect_row_closed(EffectSet::new()),
                    Some(eff_ann) => match &eff_ann.explicit_tags {
                        None => self.subst.fresh_effect_row_open(EffectSet::new()),
                        Some(tags) => {
                            let mut concrete = EffectSet::new();
                            let mut open_var_id = None;
                            for t in tags {
                                if let Some(et) = EffectTag::from_name(&t.node) {
                                    concrete.insert(et);
                                } else if let Some(&eid) =
                                    self.type_param_scope.effect_rows.get(&t.node)
                                {
                                    open_var_id = Some(eid);
                                } else {
                                    self.diags.error(
                                        "E_UNKNOWN_EFFECT",
                                        format!("unknown effect tag `{}`", t.node),
                                        t.span,
                                    );
                                }
                            }
                            if let Some(eid) = open_var_id {
                                for et in concrete {
                                    let _ = self.subst.add_effect_to_row(eid, et);
                                }
                                eid
                            } else {
                                self.subst.fresh_effect_row_closed(concrete)
                            }
                        }
                    },
                };
                Ty::Fn {
                    inout: *inout,
                    params: resolved_params,
                    ret: Box::new(resolved_ret),
                    effect: eff_id,
                }
            }
        }
    }

    // =========================================================================
    // Scope, Closure Capture & Local Helpers
    // =========================================================================

    pub(crate) fn cur_scope_floor(&self) -> usize {
        self.closure_frames.last().map_or(0, |f| f.scope_floor)
    }

    pub(crate) fn cur_loop_floor(&self) -> usize {
        self.closure_frames.last().map_or(0, |f| f.loop_floor)
    }

    pub(crate) fn cur_is_effectful(&self) -> bool {
        if let Some(frame) = self.closure_frames.last() {
            frame.is_effectful
        } else {
            self.fn_sigs[self.cur_fn_idx].is_effectful
        }
    }

    pub(crate) fn cur_callable_name(&self) -> String {
        if self.closure_frames.is_empty() {
            self.fn_sigs[self.cur_fn_idx].name.clone()
        } else {
            "<closure>".to_string()
        }
    }

    pub(crate) fn record_direct_effect(&mut self, tag: EffectTag) {
        if let Some(frame) = self.closure_frames.last_mut() {
            frame.direct_effects.insert(tag);
        } else {
            self.direct_effects[self.cur_fn_idx].insert(tag);
        }
    }

    pub(crate) fn record_call_edge(&mut self, callee_id: FnId, span: Span) {
        if let Some(frame) = self.closure_frames.last_mut() {
            frame.called_fns.push((callee_id, span));
        } else {
            self.call_graph[self.cur_fn_idx].push((callee_id, span));
        }
    }

    /// Computes concrete effects directly or transitively performed by an already-checked function
    /// (excluding open callback effect parameters).
    pub(crate) fn fn_own_concrete_effects(&self, start: FnId) -> EffectSet {
        let mut out = EffectSet::new();
        let mut visited = HashSet::new();
        let mut stack = vec![start];
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            let idx = id.0 as usize;
            if let Some(effs) = self.direct_effects.get(idx) {
                for &e in effs {
                    out.insert(e);
                }
            }
            if let Some(callees) = self.call_graph.get(idx) {
                for &(cid, _) in callees {
                    stack.push(cid);
                }
            }
        }
        out
    }

    pub(crate) fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    pub(crate) fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    pub(crate) fn alloc_local(&mut self) -> LocalId {
        let id = LocalId(self.next_local_id);
        self.next_local_id += 1;
        id
    }

    pub(crate) fn register_shadow_check(&mut self, name: &str, span: Span) {
        // Warn when shadowing a user-imported module alias (`use net; let net = 42`).
        if let Some(mod_path) = self.imported_modules[self.cur_module_id.0 as usize].get(name)
            && mod_path.first().map(|s| s.as_str()) != Some("std")
        {
            self.diags.warning(
                "W_SHADOW_IMPORT",
                format!(
                    "local binding `{name}` shadows imported module alias `{name}` (`{}`)",
                    mod_path.join("::")
                ),
                span,
            );
        }
        let floor = self.cur_scope_floor();
        let depth = self.scopes.len().saturating_sub(1);
        if depth > floor {
            for scope in self.scopes[floor..depth].iter().rev() {
                if let Some(outer) = scope.get(name) {
                    if outer.is_mut {
                        self.shadow_candidates.push(ShadowWarningCandidate {
                            outer_id: outer.id,
                            name: name.to_string(),
                            shadow_span: span,
                            inner_scope_depth: depth,
                        });
                    }
                    break;
                }
            }
        }
    }

    fn record_editor_type(&mut self, span: Span, ty: &Ty) {
        if self.cur_module_id == self.root_module_id
            && let Some(sites) = &mut self.editor_types
        {
            sites.push((span, ty.clone()));
        }
    }

    pub(crate) fn alloc_local_binding(
        &mut self,
        name: String,
        is_mut: bool,
        ty: Ty,
        span: Span,
    ) -> LocalId {
        self.register_shadow_check(&name, span);
        self.record_editor_type(span, &ty);
        let id = self.alloc_local();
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

    /// Resolves `name` as either a local binding in the current function/closure or a captured
    /// outer binding (automatically chaining captures across nested closures).
    pub(crate) fn lookup_local_or_capture(&mut self, name: &str) -> Option<(TypedExprKind, Ty, bool)> {
        let floor = self.cur_scope_floor();
        let cur_depth = self.scopes.len().saturating_sub(1);
        let mut found: Option<(usize, LocalBinding)> = None;
        for (idx, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(b) = scope.get(name) {
                found = Some((idx, b.clone()));
                break;
            }
        }
        let (found_idx, b) = found?;
        if found_idx >= floor {
            for cand in &self.shadow_candidates {
                if cand.outer_id == b.id && cur_depth < cand.inner_scope_depth {
                    self.outer_mut_used_after_shadow.insert(b.id);
                }
            }
            return Some((TypedExprKind::Local(b.id, b.name), b.ty, true));
        }

        // Captured from an outer function or enclosing closure! Chain through all intervening frames.
        let first_frame = self
            .closure_frames
            .iter()
            .position(|f| f.scope_floor > found_idx)?;
        let mut prev_cap_idx = 0usize;
        let origin_key = (found_idx, b.id);
        for fi in first_frame..self.closure_frames.len() {
            if let Some(&existing) = self.closure_frames[fi].capture_by_origin.get(&origin_key) {
                prev_cap_idx = existing;
            } else {
                let source = if fi == first_frame {
                    CaptureSource::OuterLocal(b.id, b.name.clone())
                } else {
                    CaptureSource::OuterCapture(prev_cap_idx)
                };
                let cap_idx = self.closure_frames[fi].captures.len();
                self.closure_frames[fi].captures.push(ClosureCapture {
                    source,
                    origin_local: b.id,
                    name: b.name.clone(),
                    ty: b.ty.clone(),
                    outer_is_mut: b.is_mut,
                });
                self.closure_frames[fi]
                    .capture_by_origin
                    .insert(origin_key, cap_idx);
                prev_cap_idx = cap_idx;
            }
        }
        Some((TypedExprKind::LoadCapture { index: prev_cap_idx }, b.ty, false))
    }

    /// Looks up a local binding strictly within the current function/closure frame for mutation.
    /// If `name` resolves to an outer variable outside the active closure, emits `E_MUT_CLOSURE_CAPTURE`.
    pub(crate) fn lookup_local_for_mutation(
        &mut self,
        name: &str,
        span: Span,
    ) -> Option<LocalBinding> {
        let floor = self.cur_scope_floor();
        let cur_depth = self.scopes.len().saturating_sub(1);
        for (idx, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(b) = scope.get(name) {
                if idx < floor {
                    self.diags.error(
                        "E_MUT_CLOSURE_CAPTURE",
                        format!(
                            "cannot mutate captured outer variable `{name}` inside a closure (closures capture outer values by immutable CoW snapshot)"
                        ),
                        span,
                    );
                    let mut dummy = b.clone();
                    dummy.is_mut = true;
                    return Some(dummy);
                }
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

    #[allow(dead_code)]
    pub(crate) fn lookup_local(&mut self, name: &str) -> Option<LocalBinding> {
        let floor = self.cur_scope_floor();
        let cur_depth = self.scopes.len().saturating_sub(1);
        for (idx, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(b) = scope.get(name) {
                if idx >= floor {
                    for cand in &self.shadow_candidates {
                        if cand.outer_id == b.id && cur_depth < cand.inner_scope_depth {
                            self.outer_mut_used_after_shadow.insert(b.id);
                        }
                    }
                }
                return Some(b.clone());
            }
        }
        None
    }

    pub(crate) fn lookup_local_readonly(&self, name: &str) -> Option<&LocalBinding> {
        let floor = self.cur_scope_floor();
        for scope in self.scopes[floor..].iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(b);
            }
        }
        None
    }

    pub(crate) fn lookup_any_lexical_readonly(&self, name: &str) -> Option<&LocalBinding> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(b);
            }
        }
        None
    }

    pub(crate) fn const_to_typed_expr(
        &self,
        ty: Ty,
        val: HirConstVal,
        rodata_id: Option<usize>,
        span: Span,
    ) -> TypedExpr {
        if let Some(const_id) = rodata_id {
            return TypedExpr {
                kind: TypedExprKind::ConstRef { const_id },
                ty,
                span,
            };
        }
        let kind = match val {
            HirConstVal::Int(v) => TypedExprKind::IntLit {
                neg: v < 0,
                raw: v.unsigned_abs(),
            },
            HirConstVal::Uint(v) => TypedExprKind::IntLit { neg: false, raw: v },
            HirConstVal::Float(v) => TypedExprKind::FloatLit(v),
            HirConstVal::Bool(b) => TypedExprKind::BoolLit(b),
            HirConstVal::Char(c) => TypedExprKind::CharLit(c),
            HirConstVal::Str(s) => TypedExprKind::StrLit(s),
            HirConstVal::Bytes(b) => TypedExprKind::BytesLit(b),
            HirConstVal::Unit => TypedExprKind::UnitLit,
            HirConstVal::Null => TypedExprKind::NullLit,
            _ => TypedExprKind::UnitLit,
        };
        TypedExpr { kind, ty, span }
    }

    /// Converts a resolved function `FnId` into a first-class `FnValue` expression.
    pub(crate) fn build_fn_value_expr(
        &mut self,
        target_fn: FnId,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let (inst_params, inst_ret, call_inst) =
            self.instantiate_fn_scheme(target_fn.0 as usize, &[], span);
        // Reject taking a function value with `mut` parameters as a first-class value (closures/fn values are by-value).
        if inst_params.iter().any(|(is_mut, _)| *is_mut) {
            self.diags.error(
                "E_INVALID_FN_VALUE",
                format!(
                    "cannot use function `{}` with `mut` parameters as a first-class function value",
                    self.fn_sigs[target_fn.0 as usize].display_name
                ),
                span,
            );
        }
        let param_tys: Vec<Ty> = inst_params.into_iter().map(|(_, t)| t).collect();
        let own_effs = self.fn_own_concrete_effects(target_fn);
        let eff_id = if self.fn_sigs[target_fn.0 as usize].is_effectful {
            if own_effs.is_empty() && !self.fn_sigs[target_fn.0 as usize].effect_param_vars.is_empty()
            {
                self.subst.fresh_effect_row_open(EffectSet::new())
            } else {
                self.subst.fresh_effect_row_closed(own_effs)
            }
        } else {
            self.subst.fresh_effect_row_closed(EffectSet::new())
        };
        let fn_ty = Ty::Fn {
            inout: false,
            params: param_tys,
            ret: Box::new(inst_ret),
            effect: eff_id,
        };
        if let Some(exp) = expected {
            if let Ty::Fn { .. } = self.subst.resolve(exp) {
                self.coerce_or_error(&fn_ty, exp, span);
            }
        }
        let display_name = self.fn_sigs[target_fn.0 as usize].display_name.clone();
        TypedExpr {
            kind: TypedExprKind::FnValue {
                target_fn,
                call_inst,
                display_name,
            },
            ty: self.subst.resolve(&fn_ty),
            span,
        }
    }

    /// Runs UFCS / free-function overload resolution over `cands` for receiver type `recv_ty`.
    pub(crate) fn resolve_fn_overload(
        &self,
        cands: &[FnId],
        recv_ty: &Ty,
    ) -> overload::OverloadResolution {
        let pairs: Vec<(FnId, Option<Ty>)> = cands
            .iter()
            .map(|&id| {
                let p0 = self.fn_sigs[id.0 as usize]
                    .params
                    .first()
                    .map(|(_, _, _, t)| t.clone());
                (id, p0)
            })
            .collect();
        overload::resolve_overload(&self.subst, &self.nominal_defs, &pairs, recv_ty)
    }

    /// Typechecks a standalone closure literal (`fn(x) { ... }`, `effect fn(x) { ... }`, `effect<io> fn(x) { ... }`).
    fn check_closure_expr(
        &mut self,
        effect: Option<&ast::EffectSpec>,
        params: &[ast::Param],
        ret_type: Option<&ast::TypeExpr>,
        body: &ast::Block,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        // Extract expected param/ret types from bidirectional context (including through `T?`).
        let exp_fn_parts: Option<(Vec<Ty>, Ty, u32)> = expected.and_then(|e| {
            let r = self.subst.resolve(e);
            match r {
                Ty::Fn {
                    inout: _,
                    params,
                    ret,
                    effect,
                } => Some((params, *ret, effect)),
                Ty::Nullable(inner) => match self.subst.resolve(&inner) {
                    Ty::Fn {
                        inout: _,
                        params,
                        ret,
                        effect,
                    } => Some((params, *ret, effect)),
                    _ => None,
                },
                _ => None,
            }
        });

        let is_effectful = effect.is_some();
        let effect_ceiling = effect.and_then(|e| {
            e.explicit_tags.as_ref().map(|tags| {
                let mut set = EffectSet::new();
                for tag in tags {
                    if let Some(et) = EffectTag::from_name(&tag.node) {
                        set.insert(et);
                    } else if !self.type_param_scope.effect_rows.contains_key(&tag.node) {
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
        let effect_ceiling = if let Some(e) = effect
            && let Some(tags) = &e.explicit_tags
            && tags
                .iter()
                .any(|t| self.type_param_scope.effect_rows.contains_key(&t.node))
        {
            None
        } else {
            effect_ceiling
        };

        let mut param_specs = Vec::with_capacity(params.len());
        let mut param_tys = Vec::with_capacity(params.len());
        let mut seen_params = HashSet::new();
        for (i, p) in params.iter().enumerate() {
            if !seen_params.insert(p.name.node.clone()) {
                self.diags.error(
                    "E_DUPLICATE_BINDING",
                    format!("duplicate closure parameter `{}`", p.name.node),
                    p.name.span,
                );
            }
            if p.is_mut
                && (i != 0
                    || !matches!(
                        expected.map(|t| self.subst.resolve(t)),
                        Some(Ty::Fn { inout: true, .. })
                    ))
            {
                self.diags.error(
                    "E_INVALID_CLOSURE_PARAM",
                    format!(
                        "closure parameter `{}` cannot be `mut` (closures take parameters by value)",
                        p.name.node
                    ),
                    p.span,
                );
            }
            let pty = match &p.ty {
                Some(te) => self.resolve_type_expr(te),
                None => exp_fn_parts
                    .as_ref()
                    .and_then(|(eps, _, _)| eps.get(i).cloned())
                    .unwrap_or_else(|| self.subst.fresh_var()),
            };
            param_tys.push(pty.clone());
            param_specs.push((LocalId(i as u32), p.name.node.clone(), p.is_mut, pty));
        }

        let ret_ty = match ret_type {
            Some(te) => self.resolve_type_expr(te),
            None => exp_fn_parts
                .as_ref()
                .map(|(_, er, _)| er.clone())
                .unwrap_or_else(|| self.subst.fresh_var()),
        };

        let eff_row_id = self.subst.fresh_effect_row_closed(EffectSet::new());

        // Save outer per-function state so closure local IDs start cleanly at 0 and smart-casts do not collide.
        let prev_next_local_id = self.next_local_id;
        let prev_ret_ty = std::mem::replace(&mut self.cur_ret_ty, ret_ty.clone());
        let prev_smart_casts = std::mem::take(&mut self.smart_casts);
        let prev_shadow_cands = std::mem::take(&mut self.shadow_candidates);
        let prev_outer_mut_used = std::mem::take(&mut self.outer_mut_used_after_shadow);

        self.next_local_id = params.len() as u32;
        let scope_floor = self.scopes.len();
        let loop_floor = self.loops.len();

        self.closure_frames.push(ClosureFrame {
            scope_floor,
            loop_floor,
            is_effectful,
            effect_ceiling: effect_ceiling.clone(),
            effect_row_id: eff_row_id,
            ret_ty: ret_ty.clone(),
            captures: Vec::new(),
            capture_by_origin: HashMap::new(),
            direct_effects: EffectSet::new(),
            called_fns: Vec::new(),
            prev_next_local_id,
        });

        self.push_scope();
        for (id, name, is_mut, ty) in &param_specs {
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

        let body_t = self.check_block(body, Some(&ret_ty));
        let body_ty = body_t.ty.clone();
        if self.is_never(&body_ty) && matches!(self.subst.resolve(&ret_ty), Ty::Var(_)) {
            let _ = self.subst.unify_exact(&ret_ty, &Ty::never());
        } else {
            self.coerce_or_error(&body_ty, &ret_ty, body.span);
        }

        self.pop_scope();
        self.emit_shadow_warnings();

        let frame = self.closure_frames.pop().unwrap();
        self.next_local_id = frame.prev_next_local_id;
        self.cur_ret_ty = prev_ret_ty;
        self.smart_casts = prev_smart_casts;
        self.shadow_candidates = prev_shadow_cands;
        self.outer_mut_used_after_shadow = prev_outer_mut_used;

        // Compute the closure's total concrete effects (direct + called functions).
        let mut total_effs = frame.direct_effects.clone();
        for &(cid, _) in &frame.called_fns {
            for e in self.fn_own_concrete_effects(cid) {
                total_effs.insert(e);
            }
        }
        if let Some(ceiling) = &frame.effect_ceiling {
            for eff in &total_effs {
                if !ceiling.contains(eff) {
                    self.diags.error(
                        "E_EFFECT_CEILING",
                        format!(
                            "closure infers effect `{eff}`, which is not allowed by its declared `effect<...>` ceiling"
                        ),
                        span,
                    );
                }
            }
        }
        // Record inferred effects on the closure's effect row.
        self.subst
            .effect_rows
            .insert(eff_row_id, EffectRowState::Closed(total_effs));

        // Lift closure into a dedicated `FnSig` + `lifted_closures` entry.
        let closure_fn_id = FnId(self.fn_sigs.len() as u32);
        let capture_tys: Vec<Ty> = frame.captures.iter().map(|c| c.ty.clone()).collect();
        let capture_exprs: Vec<TypedExpr> = frame
            .captures
            .iter()
            .map(|c| {
                let kind = match &c.source {
                    CaptureSource::OuterLocal(lid, lname) => {
                        TypedExprKind::Local(*lid, lname.clone())
                    }
                    CaptureSource::OuterCapture(outer_idx) => {
                        TypedExprKind::LoadCapture { index: *outer_idx }
                    }
                };
                TypedExpr {
                    kind,
                    ty: c.ty.clone(),
                    span,
                }
            })
            .collect();

        let closure_name = format!("__closure_{}", closure_fn_id.0);
        self.fn_sigs.push(FnSig {
            id: closure_fn_id,
            module_id: self.cur_module_id,
            name: closure_name,
            display_name: "<closure>".to_string(),
            assoc_type: None,
            is_pub: false,
            is_closure: true,
            capture_tys,
            is_effectful: frame.is_effectful,
            effect_ceiling: frame.effect_ceiling,
            effect_param_vars: Vec::new(),
            explicit_params: Vec::new(),
            params: param_specs,
            ret_ty: self.subst.resolve(&ret_ty),
            is_polymorphic: false,
            scheme: FnScheme::default(),
            span,
        });
        self.direct_effects.push(frame.direct_effects);
        self.call_graph.push(frame.called_fns);
        self.lifted_closures.push((closure_fn_id, body_t));

        TypedExpr {
            kind: TypedExprKind::MakeClosure {
                fn_id: closure_fn_id,
                captures: capture_exprs,
            },
            ty: Ty::Fn {
                inout: params.first().is_some_and(|p| p.is_mut),
                params: param_tys,
                ret: Box::new(self.subst.resolve(&ret_ty)),
                effect: eff_row_id,
            },
            span,
        }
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

    pub(crate) fn analyze_cond_refinements_in_scope(
        &self,
        cond: &ast::Expr,
    ) -> smart_cast::CondRefinements {
        analyze_cond_refinements(cond, &|name| {
            self.lookup_local_readonly(name).map(|b| b.id)
        })
    }

    pub(crate) fn maybe_apply_smart_cast(
        &self,
        ast_expr: &ast::Expr,
        expr: TypedExpr,
    ) -> TypedExpr {
        if self.suppress_smart_cast {
            return expr;
        }
        if let Some(sp) =
            extract_ast_smart_place(ast_expr, &|name| self.lookup_local_readonly(name).map(|b| b.id))
        {
            if self.smart_casts.is_non_null(&sp) {
                if let Some(inner_ty) = self.unwrap_nullable_ty(&expr.ty) {
                    let span = expr.span;
                    return TypedExpr {
                        kind: TypedExprKind::UnwrapNullable(Box::new(expr)),
                        ty: inner_ty,
                        span,
                    };
                }
            }
        }
        expr
    }

    pub(crate) fn invalidate_mutated_in_loop(
        &mut self,
        body: &ast::Block,
        header_expr: Option<&ast::Expr>,
    ) {
        let mut names = HashSet::new();
        smart_cast::collect_mutated_var_names_in_block(body, &mut names);
        if let Some(h) = header_expr {
            smart_cast::collect_mutated_in_expr(h, &mut names);
        }
        let ids: Vec<LocalId> = names
            .iter()
            .filter_map(|n| self.lookup_local_readonly(n).map(|b| b.id))
            .collect();
        for id in ids {
            self.smart_casts.invalidate_local(id);
        }
    }

    // =========================================================================
    // Blocks & Statements
    // =========================================================================

    pub(crate) fn check_block(&mut self, block: &ast::Block, expected: Option<&Ty>) -> TypedBlock {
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
                pattern,
                ty,
                value,
            } => self.check_let_stmt(*is_mut, pattern, ty.as_ref(), value, stmt.span),
            ast::StmtKind::Assign { target, value } => {
                if !target.projections.is_empty() {
                    return self.check_index_assign(target, value, stmt.span);
                }
                let binding = self.lookup_local_for_mutation(&target.base.node, target.base.span);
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
                // Immediately invalidate any active smart-cast on `id` (`LANGUAGE.md §3.2`)!
                self.smart_casts.invalidate_local(id);
                TypedStmt::Assign {
                    id,
                    name: target.base.node.clone(),
                    target_ty,
                    value: val_expr,
                    span: stmt.span,
                }
            }
            ast::StmtKind::While { cond, body } => {
                self.invalidate_mutated_in_loop(body, Some(cond));
                let bool_ty = Ty::bool();
                let cond_expr = self.check_expr(cond, Some(&bool_ty));
                self.coerce_or_error(&cond_expr.ty, &bool_ty, cond.span);

                let refinements = self.analyze_cond_refinements_in_scope(cond);
                let saved_sc = self.smart_casts.clone();
                self.smart_casts.apply_refinements(&refinements.when_true);
                self.loops.push(LoopContext {
                    break_ty: Some(Ty::unit()),
                    saw_break: false,
                });
                let body_block = self.check_block(body, Some(&Ty::unit()));
                self.loops.pop();
                self.smart_casts = saved_sc;
                TypedStmt::While {
                    cond: cond_expr,
                    body: body_block,
                    span: stmt.span,
                }
            }
            ast::StmtKind::WhileLet {
                pattern,
                scrutinee,
                body,
            } => self.check_while_let_stmt(pattern, scrutinee, body, stmt.span),
            ast::StmtKind::For {
                pattern,
                iter,
                body,
            } => {
                self.invalidate_mutated_in_loop(body, Some(iter));
                self.check_for_stmt(pattern, iter, body, stmt.span)
            }
            ast::StmtKind::Expr(e) => TypedStmt::Expr(self.check_expr(e, None)),
        }
    }

    // =========================================================================
    // Expressions
    // =========================================================================

    pub(crate) fn check_expr(&mut self, expr: &ast::Expr, expected: Option<&Ty>) -> TypedExpr {
        let value = self.check_expr_inner(expr, expected);
        self.record_editor_type(expr.span, &value.ty);
        if matches!(
            self.subst.resolve(&value.ty),
            Ty::Handle(HandleKind::Inbox, ..)
        ) {
            self.diags.error(
                "E_INBOX_ESCAPE",
                "an inbox can only receive on its owning worker",
                expr.span,
            );
        }
        if let Some(ty @ Ty::Concrete(HirType::Dyn(_))) = expected.map(|t| self.subst.resolve(t))
            && self.subst.resolve(&value.ty) != ty
            && !self.is_never(&value.ty)
        {
            return TypedExpr {
                kind: TypedExprKind::BoxDyn(Box::new(value)),
                ty,
                span: expr.span,
            };
        }
        value
    }

    fn check_expr_inner(&mut self, expr: &ast::Expr, expected: Option<&Ty>) -> TypedExpr {
        if let Some(value) = self.os_reference(expr, expected) {
            return value;
        }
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
                ty: Ty::DynArray(Box::new(Ty::int(IntKind::U8))),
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
            ast::ExprKind::TypeRef { path, type_args } => {
                // 1. Active `const N: usize` generic parameter in expression position (`0..N`, `N + 1`).
                if path.len() == 1
                    && type_args.is_empty()
                    && let Some(&cid) = self.type_param_scope.const_vars.get(&path[0])
                {
                    let dim = self.subst.resolve_const_dim_lossy(&ConstDim::Var(cid));
                    return TypedExpr {
                        kind: TypedExprKind::ConstParam(dim),
                        ty: Ty::int(IntKind::Usize),
                        span: expr.span,
                    };
                }
                // 2. Const item path (`MAX_PORT`, `mod::MAX_PORT`, `.rodata` composite consts)
                if type_args.is_empty()
                    && let Some((cty, cval, rodata_id)) = self.resolve_const_path(path, expr.span)
                {
                    return self.const_to_typed_expr(cty, cval, rodata_id, expr.span);
                }
                self.diags.error(
                    "E_UNEXPECTED_TYPE_REF",
                    format!(
                        "unexpected type name `{}` used as value (expected constructor or associated call)",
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
            ast::ExprKind::TupleLit(elems) => {
                let exp_elems: Vec<Option<Ty>> = match expected.map(|e| self.subst.resolve(e)) {
                    Some(Ty::Tuple(ts)) if ts.len() == elems.len() => {
                        ts.into_iter().map(Some).collect()
                    }
                    _ => vec![None; elems.len()],
                };
                let mut telems = Vec::with_capacity(elems.len());
                let mut ttys = Vec::with_capacity(elems.len());
                for (e, exp) in elems.iter().zip(exp_elems.iter()) {
                    let te = self.check_expr(e, exp.as_ref());
                    if let Some(ex) = exp {
                        self.coerce_or_error(&te.ty, ex, e.span);
                        ttys.push(ex.clone());
                    } else {
                        ttys.push(te.ty.clone());
                    }
                    telems.push(te);
                }
                TypedExpr {
                    kind: TypedExprKind::MakeTuple(telems),
                    ty: Ty::Tuple(ttys),
                    span: expr.span,
                }
            }
            ast::ExprKind::TupleIndex { receiver, index } => {
                let recv_t = self.check_expr(receiver, None);
                let elem_ty = self.resolve_tuple_elem_ty(&recv_t.ty, index.node, index.span);
                let access = TypedExpr {
                    kind: TypedExprKind::TupleIndex {
                        receiver: Box::new(recv_t),
                        index: index.node,
                    },
                    ty: elem_ty,
                    span: expr.span,
                };
                self.maybe_apply_smart_cast(expr, access)
            }
            ast::ExprKind::ArrayLit(elems) => {
                let exp_elem = expected.and_then(|e| match self.subst.resolve(e) {
                    Ty::Array(et, _) => Some(*et),
                    _ => None,
                });
                let mut telems = Vec::with_capacity(elems.len());
                let mut acc_elem_ty = exp_elem.clone();
                for e in elems {
                    let te = self.check_expr(e, acc_elem_ty.as_ref());
                    acc_elem_ty = Some(match acc_elem_ty {
                        None => te.ty.clone(),
                        Some(prev) => {
                            if exp_elem.is_some() {
                                self.coerce_or_error(&te.ty, &prev, e.span);
                                prev
                            } else {
                                self.join_types(&prev, &te.ty, e.span)
                            }
                        }
                    });
                    telems.push(te);
                }
                let elem_ty = acc_elem_ty.unwrap_or_else(|| self.subst.fresh_var());
                let len = telems.len();
                TypedExpr {
                    kind: TypedExprKind::MakeArray {
                        elems: telems,
                        elem_ty: elem_ty.clone(),
                    },
                    ty: Ty::Array(Box::new(elem_ty), ConstDim::Concrete(len)),
                    span: expr.span,
                }
            }
            ast::ExprKind::ArrayRepeat { elem, count } => {
                let exp_elem = expected.and_then(|e| match self.subst.resolve(e) {
                    Ty::Array(et, _) => Some(*et),
                    _ => None,
                });
                let te = self.check_expr(elem, exp_elem.as_ref());
                let elem_ty = if let Some(ex) = exp_elem {
                    self.coerce_or_error(&te.ty, &ex, elem.span);
                    ex
                } else {
                    te.ty.clone()
                };
                let count_dim = self.resolve_const_dim_ast(count);
                TypedExpr {
                    kind: TypedExprKind::MakeArrayRepeat {
                        elem: Box::new(te),
                        elem_ty: elem_ty.clone(),
                        count: count_dim.clone(),
                    },
                    ty: Ty::Array(Box::new(elem_ty), count_dim),
                    span: expr.span,
                }
            }
            ast::ExprKind::RecordLit { base, fields } => {
                self.check_record_lit(base.as_deref(), fields, expected, expr.span)
            }
            ast::ExprKind::NominalRecordLit {
                path,
                type_args,
                base,
                fields,
            } => self.check_nominal_record_lit(path, type_args, base.as_deref(), fields, expr.span),
            ast::ExprKind::OptFieldAccess { receiver, field } => {
                self.check_opt_chain(receiver, |tmp_expr, span| ast::Expr {
                    kind: ast::ExprKind::FieldAccess {
                        receiver: Box::new(tmp_expr),
                        field: field.clone(),
                    },
                    span,
                }, expr.span)
            }
            ast::ExprKind::OptTupleIndex { receiver, index } => {
                self.check_opt_chain(receiver, |tmp_expr, span| ast::Expr {
                    kind: ast::ExprKind::TupleIndex {
                        receiver: Box::new(tmp_expr),
                        index: index.clone(),
                    },
                    span,
                }, expr.span)
            }
            ast::ExprKind::OptMethodCall {
                receiver,
                method,
                type_args,
                args,
            } => self.check_opt_chain(
                receiver,
                |tmp_expr, span| ast::Expr {
                    kind: ast::ExprKind::MethodCall {
                        receiver: Box::new(tmp_expr),
                        method: method.clone(),
                        type_args: type_args.clone(),
                        args: args.clone(),
                    },
                    span,
                },
                expr.span,
            ),
            ast::ExprKind::Spawn {
                fallible,
                inbox,
                capacity,
                body,
            } => self.check_spawn(
                *fallible,
                inbox.as_ref(),
                capacity.as_deref(),
                body,
                expected,
                expr.span,
            ),
            ast::ExprKind::Closure {
                effect,
                params,
                ret_type,
                body,
            } => self.check_closure_expr(
                effect.as_ref(),
                params,
                ret_type.as_ref(),
                body,
                expected,
                expr.span,
            ),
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
                if let Some((kind, ty, is_local)) = self.lookup_local_or_capture(name) {
                    let local_expr = TypedExpr {
                        kind,
                        ty,
                        span: expr.span,
                    };
                    if is_local {
                        self.maybe_apply_smart_cast(expr, local_expr)
                    } else {
                        local_expr
                    }
                } else if let Some(&cid) = self.type_param_scope.const_vars.get(name) {
                    let dim = self.subst.resolve_const_dim_lossy(&ConstDim::Var(cid));
                    TypedExpr {
                        kind: TypedExprKind::ConstParam(dim),
                        ty: Ty::int(IntKind::Usize),
                        span: expr.span,
                    }
                } else if let Some((cty, cval, rodata_id)) =
                    self.resolve_const_path(&[name.clone()], expr.span)
                {
                    self.const_to_typed_expr(cty, cval, rodata_id, expr.span)
                } else {
                    let cands = self.lookup_fn_candidates(name);
                    if !cands.is_empty() {
                        let chosen = if cands.len() == 1 {
                            cands[0]
                        } else if let Some(exp) = expected
                            && let Ty::Fn { params, .. } = self.subst.resolve(exp)
                            && let Some(p0) = params.first()
                        {
                            match self.resolve_fn_overload(&cands, p0) {
                                overload::OverloadResolution::Unique(id) => id,
                                _ => {
                                    self.diags.error(
                                        "E_AMBIGUOUS_CALL",
                                        format!("ambiguous function value `{name}` (multiple overloads in scope)"),
                                        expr.span,
                                    );
                                    cands[0]
                                }
                            }
                        } else {
                            self.diags.error(
                                "E_AMBIGUOUS_CALL",
                                format!("ambiguous function value `{name}` (multiple overloads in scope; annotate expected function type)"),
                                expr.span,
                            );
                            cands[0]
                        };
                        return self.build_fn_value_expr(chosen, expected, expr.span);
                    }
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
                if let Some((cty, cval, rodata_id)) = self.resolve_const_path(parts, expr.span) {
                    return self.const_to_typed_expr(cty, cval, rodata_id, expr.span);
                }
                if parts.len() >= 2 {
                    let mod_key = parts[..parts.len() - 1].join("::");
                    let fn_name = parts.last().unwrap();
                    let cands = self.lookup_module_fns(&mod_key, fn_name, expr.span);
                    if !cands.is_empty() {
                        return self.build_fn_value_expr(cands[0], expected, expr.span);
                    }
                }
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
                type_args,
                args,
            } => self.check_call(callee, type_args, args, expr.span),
            ast::ExprKind::MethodCall {
                receiver,
                method,
                type_args,
                args,
            } => self.check_method_call(receiver, method, type_args, args, expr.span),
            ast::ExprKind::FieldAccess { receiver, field } => {
                self.check_field_access(expr, receiver, field, expr.span)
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

                let refinements = self.analyze_cond_refinements_in_scope(cond);
                let saved_sc = self.smart_casts.clone();

                // Check `then` branch with `when_true` smart-casts applied.
                self.smart_casts.apply_refinements(&refinements.when_true);
                let then_t = self.check_block(then_block, expected);
                let then_sc = self.smart_casts.clone();

                // Check `else` branch (if present) with `when_false` smart-casts applied.
                self.smart_casts = saved_sc;
                self.smart_casts.apply_refinements(&refinements.when_false);

                if let Some(el_ast) = else_branch {
                    let else_t = self.check_expr(el_ast, expected);
                    let else_sc = self.smart_casts.clone();

                    if self.is_never(&then_t.ty) && !self.is_never(&else_t.ty) {
                        self.smart_casts = else_sc;
                    } else if self.is_never(&else_t.ty) && !self.is_never(&then_t.ty) {
                        self.smart_casts = then_sc;
                    } else {
                        self.smart_casts = then_sc.intersect(&else_sc);
                    }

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
                    let else_sc = self.smart_casts.clone();
                    if self.is_never(&then_t.ty) {
                        self.smart_casts = else_sc;
                    } else {
                        self.smart_casts = then_sc.intersect(&else_sc);
                    }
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
            } => self.check_general_if_let(
                pattern,
                scrutinee,
                then_block,
                else_branch.as_deref(),
                expected,
                expr.span,
            ),
            ast::ExprKind::Match { scrutinee, arms } => {
                let scrut_t = self.check_expr(scrutinee, None);
                self.check_general_match(scrut_t, arms, expected, expr.span)
            }
            ast::ExprKind::Loop { body } => {
                self.invalidate_mutated_in_loop(body, None);
                let saved_sc = self.smart_casts.clone();
                self.loops.push(LoopContext {
                    break_ty: None,
                    saw_break: false,
                });
                let body_t = self.check_block(body, Some(&Ty::unit()));
                let ctx = self.loops.pop().unwrap();
                self.smart_casts = saved_sc;
                let ty = if ctx.saw_break {
                    ctx.break_ty.unwrap_or_else(Ty::unit)
                } else {
                    Ty::never()
                };
                TypedExpr {
                    kind: TypedExprKind::Loop { body: body_t },
                    ty,
                    span: expr.span,
                }
            }
            ast::ExprKind::Break { value } => {
                if self.loops.len() <= self.cur_loop_floor() {
                    self.diags.error(
                        "E_BREAK_OUTSIDE_LOOP",
                        "`break` cannot target a loop outside the current function/closure",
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
                if self.loops.len() <= self.cur_loop_floor() {
                    self.diags.error(
                        "E_CONTINUE_OUTSIDE_LOOP",
                        "`continue` cannot target a loop outside the current function/closure",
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

    /// Short-circuiting optional chaining (`x?.field`, `x?.0`, `x?.method(args)`).
    fn check_opt_chain(
        &mut self,
        receiver: &ast::Expr,
        build_inner: impl FnOnce(ast::Expr, Span) -> ast::Expr,
        span: Span,
    ) -> TypedExpr {
        let scrut_t = self.check_expr(receiver, None);
        let inner_ty = match self.subst.resolve(&scrut_t.ty) {
            Ty::Nullable(inner) => *inner,
            Ty::Concrete(HirType::Nullable(inner)) => Ty::Concrete(*inner),
            Ty::Var(_) => {
                let fresh = self.subst.fresh_var();
                let _ = self
                    .subst
                    .unify_exact(&scrut_t.ty, &Ty::nullable(fresh.clone()));
                fresh
            }
            other => {
                self.diags.error(
                    "E_OPT_CHAIN_NON_NULLABLE",
                    format!(
                        "optional chaining `?.` requires a nullable receiver `T?`, found `{}` (use `.` instead)",
                        self.subst.format_ty_with_defs(&other, &self.nominal_defs)
                    ),
                    receiver.span,
                );
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: Ty::nullable(self.subst.fresh_var()),
                    span,
                };
            }
        };

        let tmp_id = self.alloc_local();
        let tmp_name = format!("__opt_{}", tmp_id.0);
        self.push_scope();
        self.scopes.last_mut().unwrap().insert(
            tmp_name.clone(),
            LocalBinding {
                id: tmp_id,
                name: tmp_name.clone(),
                is_mut: false,
                ty: inner_ty.clone(),
            },
        );
        let tmp_ast = ast::Expr {
            kind: ast::ExprKind::Ident(tmp_name.clone()),
            span: receiver.span,
        };
        let inner_ast = build_inner(tmp_ast, span);
        let saved_sc = self.smart_casts.clone();
        let some_expr = self.check_expr(&inner_ast, None);
        self.smart_casts = saved_sc;
        self.pop_scope();

        let res_ty = Ty::nullable(some_expr.ty.clone());
        TypedExpr {
            kind: TypedExprKind::OptChain {
                scrutinee: Box::new(scrut_t),
                binding: (tmp_id, tmp_name, inner_ty),
                some_expr: Box::new(some_expr),
            },
            ty: res_ty,
            span,
        }
    }

    fn check_record_lit(
        &mut self,
        base: Option<&ast::Expr>,
        fields: &[ast::RecordLitField],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if let Some(base_ast) = base {
            let base_t = self.check_expr(base_ast, None);
            let base_res = self.subst.resolve(&base_t.ty);
            let mut seen = HashSet::new();
            let mut updates = Vec::with_capacity(fields.len());

            match base_res {
                Ty::Record {
                    fields: mut base_fields,
                    tail,
                } => {
                    for f in fields {
                        if !seen.insert(f.name.node.clone()) {
                            self.diags.error(
                                "E_DUPLICATE_FIELD",
                                format!("duplicate field `{}` in record update", f.name.node),
                                f.name.span,
                            );
                            continue;
                        }
                        if let Some(existing) = base_fields.get(&f.name.node).cloned() {
                            let val_t = self.check_expr(&f.value, Some(&existing.ty));
                            self.coerce_or_error(&val_t.ty, &existing.ty, f.value.span);
                            updates.push((f.name.node.clone(), val_t));
                        } else {
                            if let Some(rid) = tail {
                                if self
                                    .subst
                                    .add_record_row_lacks(rid, f.name.node.clone())
                                    .is_err()
                                {
                                    self.diags.error(
                                        "E_ROW_LACKS",
                                        format!(
                                            "cannot extend record with field `{}` because row already contains it",
                                            f.name.node
                                        ),
                                        f.name.span,
                                    );
                                }
                            }
                            let val_t = self.check_expr(&f.value, None);
                            base_fields.insert(
                                f.name.node.clone(),
                                RecordFieldTy {
                                    ty: val_t.ty.clone(),
                                    optional: false,
                                },
                            );
                            updates.push((f.name.node.clone(), val_t));
                        }
                    }
                    return TypedExpr {
                        kind: TypedExprKind::RecordUpdate {
                            base: Box::new(base_t),
                            updates,
                        },
                        ty: Ty::Record {
                            fields: base_fields,
                            tail,
                        },
                        span,
                    };
                }
                Ty::Nominal {
                    def_id,
                    args,
                    const_args,
                } => {
                    if !self.check_nominal_row_accessible(def_id, base_ast.span) {
                        return TypedExpr {
                            kind: TypedExprKind::UnitLit,
                            ty: self.subst.fresh_var(),
                            span,
                        };
                    }
                    let NominalBodyKind::Record(nom_fields) =
                        self.instantiate_nominal_body(def_id, &args, &const_args)
                    else {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "cannot use record update on non-record nominal type `{}`",
                                self.nominal_defs[def_id.0 as usize].name
                            ),
                            base_ast.span,
                        );
                        return TypedExpr {
                            kind: TypedExprKind::UnitLit,
                            ty: self.subst.fresh_var(),
                            span,
                        };
                    };
                    let mut out_fields: BTreeMap<String, RecordFieldTy> =
                        nom_fields.into_iter().collect();
                    for f in fields {
                        if !seen.insert(f.name.node.clone()) {
                            self.diags.error(
                                "E_DUPLICATE_FIELD",
                                format!("duplicate field `{}` in record update", f.name.node),
                                f.name.span,
                            );
                            continue;
                        }
                        if let Some(existing) = out_fields.get(&f.name.node).cloned() {
                            let val_t = self.check_expr(&f.value, Some(&existing.ty));
                            self.coerce_or_error(&val_t.ty, &existing.ty, f.value.span);
                            updates.push((f.name.node.clone(), val_t));
                        } else {
                            let val_t = self.check_expr(&f.value, None);
                            out_fields.insert(
                                f.name.node.clone(),
                                RecordFieldTy {
                                    ty: val_t.ty.clone(),
                                    optional: false,
                                },
                            );
                            updates.push((f.name.node.clone(), val_t));
                        }
                    }
                    return TypedExpr {
                        kind: TypedExprKind::RecordUpdate {
                            base: Box::new(base_t),
                            updates,
                        },
                        ty: Ty::Record {
                            fields: out_fields,
                            tail: None,
                        },
                        span,
                    };
                }
                other => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "record update base `..expr` must be a record, found `{}`",
                            self.subst.format_ty_with_defs(&other, &self.nominal_defs)
                        ),
                        base_ast.span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    };
                }
            }
        }

        // Plain anonymous record literal `{ a: 1, b: "hi" }`
        let exp_fields: BTreeMap<String, RecordFieldTy> =
            match expected.map(|e| self.subst.resolve(e)) {
                Some(Ty::Record { fields: ef, .. }) => ef,
                _ => BTreeMap::new(),
            };
        let mut seen = HashSet::new();
        let mut out_fields = BTreeMap::new();
        let mut typed_fields = Vec::with_capacity(fields.len());
        for f in fields {
            if !seen.insert(f.name.node.clone()) {
                self.diags.error(
                    "E_DUPLICATE_FIELD",
                    format!("duplicate field `{}` in record literal", f.name.node),
                    f.name.span,
                );
                continue;
            }
            let exp_f = exp_fields.get(&f.name.node).map(|rf| rf.ty.clone());
            let val_t = self.check_expr(&f.value, exp_f.as_ref());
            let field_ty = if let Some(ef) = exp_f {
                self.coerce_or_error(&val_t.ty, &ef, f.value.span);
                ef
            } else {
                val_t.ty.clone()
            };
            out_fields.insert(
                f.name.node.clone(),
                RecordFieldTy {
                    ty: field_ty,
                    optional: false,
                },
            );
            typed_fields.push((f.name.node.clone(), val_t));
        }
        TypedExpr {
            kind: TypedExprKind::MakeRecord {
                fields: typed_fields,
            },
            ty: Ty::Record {
                fields: out_fields,
                tail: None,
            },
            span,
        }
    }

    fn check_nominal_record_lit(
        &mut self,
        path: &[String],
        type_args: &[ast::TypeArg],
        base: Option<&ast::Expr>,
        fields: &[ast::RecordLitField],
        span: Span,
    ) -> TypedExpr {
        let Some(def_id) = self.lookup_nominal_path(path, span) else {
            self.diags.error(
                "E_UNKNOWN_TYPE",
                format!("unknown nominal record type `{}`", path.join("::")),
                span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: self.subst.fresh_var(),
                span,
            };
        };
        if !self.check_nominal_internals_accessible(def_id, span, "construct") {
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: self.subst.fresh_var(),
                span,
            };
        }

        let (nom_args, nom_cargs) = self.split_nominal_type_args(def_id, type_args, span, true);
        let nom_ty = Ty::Nominal {
            def_id,
            args: nom_args.clone(),
            const_args: nom_cargs.clone(),
        };

        let NominalBodyKind::Record(nom_fields) =
            self.instantiate_nominal_body(def_id, &nom_args, &nom_cargs)
        else {
            self.diags.error(
                "E_TYPE_MISMATCH",
                format!(
                    "`{}` is not a nominal record type (use `{}(...)` constructor instead)",
                    self.nominal_defs[def_id.0 as usize].name,
                    self.nominal_defs[def_id.0 as usize].name
                ),
                span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: nom_ty,
                span,
            };
        };

        let base_t = if let Some(b_ast) = base {
            let bt = self.check_expr(b_ast, Some(&nom_ty));
            if self.unify_types(&bt.ty, &nom_ty, b_ast.span).is_err() {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "functional update base `..` must have type `{}`, found `{}`",
                        self.subst.format_ty_with_defs(&nom_ty, &self.nominal_defs),
                        self.subst.format_ty_with_defs(&bt.ty, &self.nominal_defs)
                    ),
                    b_ast.span,
                );
            }
            Some(bt)
        } else {
            None
        };

        let mut seen = HashSet::new();
        let mut typed_fields = Vec::with_capacity(fields.len());
        for f in fields {
            if !seen.insert(f.name.node.clone()) {
                self.diags.error(
                    "E_DUPLICATE_FIELD",
                    format!(
                        "duplicate field `{}` in `{}` literal",
                        f.name.node,
                        self.nominal_defs[def_id.0 as usize].name
                    ),
                    f.name.span,
                );
                continue;
            }
            let Some((_, rf)) = nom_fields.iter().find(|(n, _)| n == &f.name.node) else {
                self.diags.error(
                    "E_UNKNOWN_FIELD",
                    format!(
                        "nominal record `{}` has no field `{}`",
                        self.nominal_defs[def_id.0 as usize].name, f.name.node
                    ),
                    f.name.span,
                );
                let _ = self.check_expr(&f.value, None);
                continue;
            };
            let val_t = self.check_expr(&f.value, Some(&rf.ty));
            self.coerce_or_error(&val_t.ty, &rf.ty, f.value.span);
            typed_fields.push((f.name.node.clone(), val_t));
        }

        if let Some(bt) = base_t {
            TypedExpr {
                kind: TypedExprKind::RecordUpdate {
                    base: Box::new(bt),
                    updates: typed_fields,
                },
                ty: self.subst.resolve(&nom_ty),
                span,
            }
        } else {
            for (fname, rf) in &nom_fields {
                if !seen.contains(fname) && !rf.optional {
                    self.diags.error(
                        "E_MISSING_FIELD",
                        format!(
                            "missing required field `{fname}` in `{}` literal",
                            self.nominal_defs[def_id.0 as usize].name
                        ),
                        span,
                    );
                }
            }
            TypedExpr {
                kind: TypedExprKind::MakeRecord {
                    fields: typed_fields,
                },
                ty: self.subst.resolve(&nom_ty),
                span,
            }
        }
    }

    pub(crate) fn resolve_field_ty(
        &mut self,
        recv_ty: &Ty,
        field: &str,
        span: Span,
        for_mutation: bool,
    ) -> Ty {
        match self.subst.resolve(recv_ty) {
            Ty::Concrete(HirType::RcStats) => {
                let valid = matches!(
                    field,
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
                        format!("unknown field `{field}` on `RcStats`"),
                        span,
                    );
                }
                Ty::int(IntKind::Usize)
            }
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => {
                if !self.check_nominal_internals_accessible(
                    def_id,
                    span,
                    if for_mutation {
                        "mutate field of"
                    } else {
                        "read field of"
                    },
                ) {
                    return self.subst.fresh_var();
                }
                match self.instantiate_nominal_body(def_id, &args, &const_args) {
                    NominalBodyKind::Record(fields) => {
                        if let Some((_, rf)) = fields.into_iter().find(|(n, _)| n == field) {
                            rf.ty
                        } else {
                            self.diags.error(
                                "E_UNKNOWN_FIELD",
                                format!(
                                    "nominal record `{}` has no field `{field}`",
                                    self.nominal_defs[def_id.0 as usize].name
                                ),
                                span,
                            );
                            self.subst.fresh_var()
                        }
                    }
                    _ => {
                        self.diags.error(
                            "E_UNKNOWN_FIELD",
                            format!(
                                "nominal type `{}` has no field `{field}`",
                                self.nominal_defs[def_id.0 as usize].name
                            ),
                            span,
                        );
                        self.subst.fresh_var()
                    }
                }
            }
            Ty::Record { fields, tail } => {
                if let Some(rf) = fields.get(field) {
                    rf.ty.clone()
                } else if let Some(rid) = tail {
                    let fty = self.subst.fresh_var();
                    let mut extra = BTreeMap::new();
                    extra.insert(
                        field.to_string(),
                        RecordFieldTy {
                            ty: fty.clone(),
                            optional: false,
                        },
                    );
                    let mut lacks = self.subst.record_row_lacks(rid);
                    if lacks.contains(field) {
                        self.diags.error(
                            "E_ROW_LACKS",
                            format!("field `{field}` is excluded by row lacks constraint"),
                            span,
                        );
                        return fty;
                    }
                    lacks.insert(field.to_string());
                    let new_tail = self.subst.fresh_record_row(lacks);
                    let root = self.subst.find_record_row(rid);
                    self.subst.record_rows.insert(
                        root,
                        RecordRowState::Bound {
                            fields: extra,
                            tail: Some(new_tail),
                        },
                    );
                    fty
                } else {
                    self.diags.error(
                        "E_UNKNOWN_FIELD",
                        format!(
                            "no field `{field}` found on type `{}`",
                            self.subst.format_ty_with_defs(recv_ty, &self.nominal_defs)
                        ),
                        span,
                    );
                    self.subst.fresh_var()
                }
            }
            Ty::Var(_) => {
                let fty = self.subst.fresh_var();
                let mut fields = BTreeMap::new();
                fields.insert(
                    field.to_string(),
                    RecordFieldTy {
                        ty: fty.clone(),
                        optional: false,
                    },
                );
                let mut lacks = BTreeSet::new();
                lacks.insert(field.to_string());
                let tail = self.subst.fresh_record_row(lacks);
                let rec = Ty::Record {
                    fields,
                    tail: Some(tail),
                };
                let _ = self.subst.unify_exact(recv_ty, &rec);
                fty
            }
            other => {
                self.diags.error(
                    "E_UNKNOWN_FIELD",
                    format!(
                        "no field `{field}` found on type `{}`",
                        self.subst.format_ty_with_defs(&other, &self.nominal_defs)
                    ),
                    span,
                );
                self.subst.fresh_var()
            }
        }
    }

    /// Probes whether `recv_ty` has a field named `field` whose type is a callable `Ty::Fn`
    /// without emitting any diagnostics (for Tier 1 callable-field dispatch).
    fn probe_callable_record_field(&self, recv_ty: &Ty, field: &str) -> Option<Ty> {
        match self.subst.resolve(recv_ty) {
            Ty::Record { fields, .. } => {
                let rf = fields.get(field)?;
                match self.subst.resolve(&rf.ty) {
                    ft @ Ty::Fn { .. } => Some(ft),
                    _ => None,
                }
            }
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => {
                let def = &self.nominal_defs[def_id.0 as usize];
                if def.is_opaque && def.module_id != self.cur_module_id {
                    return None;
                }
                if let NominalBodyKind::Record(fields) =
                    self.instantiate_nominal_body(def_id, &args, &const_args)
                    && let Some((_, rf)) = fields.into_iter().find(|(n, _)| n == field)
                    && let ft @ Ty::Fn { .. } = self.subst.resolve(&rf.ty)
                {
                    return Some(ft);
                }
                None
            }
            _ => None,
        }
    }

    pub(crate) fn resolve_tuple_elem_ty(&mut self, recv_ty: &Ty, index: usize, span: Span) -> Ty {
        match self.subst.resolve(recv_ty) {
            Ty::Tuple(elems) => {
                if let Some(t) = elems.get(index) {
                    t.clone()
                } else {
                    self.diags.error(
                        "E_UNKNOWN_FIELD",
                        format!(
                            "tuple index `.{index}` out of bounds for {}-tuple `{}`",
                            elems.len(),
                            self.subst.format_ty_with_defs(recv_ty, &self.nominal_defs)
                        ),
                        span,
                    );
                    self.subst.fresh_var()
                }
            }
            other => {
                self.diags.error(
                    "E_UNKNOWN_FIELD",
                    format!(
                        "cannot apply tuple index `.{index}` to non-tuple type `{}`",
                        self.subst.format_ty_with_defs(&other, &self.nominal_defs)
                    ),
                    span,
                );
                self.subst.fresh_var()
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
                Ty::Nullable(inner) => {
                    if let Ty::Concrete(HirType::Int(k)) = self.subst.resolve(&inner) {
                        if !neg || k.is_signed() {
                            return Ty::int(k);
                        }
                    }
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

                let refinements = self.analyze_cond_refinements_in_scope(lhs);
                let saved_sc = self.smart_casts.clone();
                if op == BinaryOp::And {
                    self.smart_casts.apply_refinements(&refinements.when_true);
                } else {
                    self.smart_casts.apply_refinements(&refinements.when_false);
                }
                let r = self.check_expr(rhs, Some(&bool_ty));
                self.coerce_or_error(&r.ty, &bool_ty, rhs.span);
                self.smart_casts = saved_sc;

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
                // Mailbox pattern bindings may still be unconstrained here.
                if matches!(self.subst.resolve(&l.ty), Ty::Var(_))
                    && matches!(self.subst.resolve(&r.ty), Ty::Concrete(HirType::Str))
                {
                    self.coerce_or_error(&l.ty, &Ty::str(), lhs.span);
                    return TypedExpr {
                        kind: TypedExprKind::StrConcat {
                            lhs: Box::new(l),
                            rhs: Box::new(r),
                        },
                        ty: Ty::str(),
                        span,
                    };
                }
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
                let is_null_cmp =
                    matches!(lhs.kind, ast::ExprKind::NullLit) || matches!(rhs.kind, ast::ExprKind::NullLit);
                let prev_suppress = self.suppress_smart_cast;
                if is_null_cmp {
                    self.suppress_smart_cast = true;
                }
                let l = self.check_expr(lhs, None);
                if !is_null_cmp
                    && let Some(call) = self.interface_call(
                        lhs,
                        &l,
                        "eq",
                        &[],
                        &[ast::CallArg {
                            expr: rhs.clone(),
                            span: rhs.span,
                            is_mut: false,
                        }],
                        span,
                    )
                {
                    return if op == BinaryOp::Eq {
                        call
                    } else {
                        TypedExpr {
                            kind: TypedExprKind::Unary {
                                op: HirUnaryOp::Not,
                                expr: Box::new(call),
                            },
                            ty: Ty::bool(),
                            span,
                        }
                    };
                }
                let r = self.check_expr(rhs, Some(&l.ty));
                self.suppress_smart_cast = prev_suppress;

                let joined = self.join_types(&l.ty, &r.ty, span);
                if !is_null_cmp {
                    self.check_not_foreign_opaque_for_op(
                        &joined,
                        span,
                        "E_OPAQUE_EQUALITY",
                        "compare for equality",
                    );
                    self.check_not_fn_type_for_op(&joined, span, "compare for equality");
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
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                let l = self.check_expr(lhs, None);
                if let Some(call) = self.interface_call(
                    lhs,
                    &l,
                    "cmp",
                    &[],
                    &[ast::CallArg {
                        expr: rhs.clone(),
                        span: rhs.span,
                        is_mut: false,
                    }],
                    span,
                ) {
                    let arms = ["Less", "Equal", "Greater"]
                        .into_iter()
                        .map(|tag| {
                            let yes = match op {
                                BinaryOp::Lt => tag == "Less",
                                BinaryOp::Le => tag != "Greater",
                                BinaryOp::Gt => tag == "Greater",
                                _ => tag != "Less",
                            };
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Tag {
                                        tag: tag.into(),
                                        args: vec![],
                                    },
                                    ty: call.ty.clone(),
                                    span,
                                },
                                guard: None,
                                body: TypedExpr {
                                    kind: TypedExprKind::BoolLit(yes),
                                    ty: Ty::bool(),
                                    span,
                                },
                            }
                        })
                        .collect();
                    return TypedExpr {
                        kind: TypedExprKind::Match {
                            scrutinee: Box::new(call),
                            arms,
                        },
                        ty: Ty::bool(),
                        span,
                    };
                }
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

    /// Typechecks an indirect call through a first-class function or closure value.
    pub(crate) fn check_indirect_call(
        &mut self,
        callee_t: TypedExpr,
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        let resolved = self.subst.resolve(&callee_t.ty);
        match resolved {
            Ty::Fn {
                inout,
                params,
                ret,
                effect,
            } => {
                let mut_local = if inout && !args.is_empty() {
                    let first = &args[0];
                    if !first.is_mut {
                        self.diags.error(
                            "E_MISSING_MUT_ARG",
                            "expected mut callback argument",
                            span,
                        );
                    }
                    self.reject_mut_args(&args[1..]);
                    Some(self.require_mut_receiver(&first.expr, "callback", span).0)
                } else {
                    self.reject_mut_args(args);
                    None
                };
                let (tags, is_open) = self.subst.effect_row_info(effect);
                if !self.cur_is_effectful() && (!tags.is_empty() || is_open) {
                    self.diags.error(
                        "E_EFFECT_IN_PURE_FN",
                        format!(
                            "cannot invoke effectful function value inside pure function `{}`",
                            self.cur_callable_name()
                        ),
                        span,
                    );
                }
                for tag in tags {
                    self.record_direct_effect(tag);
                }
                if args.len() != params.len() {
                    self.diags.error(
                        "E_ARITY_MISMATCH",
                        format!(
                            "function value expects {} argument(s), found {}",
                            params.len(),
                            args.len()
                        ),
                        span,
                    );
                }
                let mut typed_args = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    let exp = params.get(i);
                    let ta = self.check_expr(&a.expr, exp);
                    if let Some(e) = exp {
                        self.coerce_or_error(&ta.ty, e, a.span);
                        typed_args.push((ta, e.clone()));
                    } else {
                        let t = ta.ty.clone();
                        typed_args.push((ta, t));
                    }
                }
                TypedExpr {
                    kind: TypedExprKind::CallIndirect {
                        mut_local,
                        callee: Box::new(callee_t),
                        args: typed_args,
                    },
                    ty: self.subst.resolve(&ret),
                    span,
                }
            }
            Ty::Var(_) => {
                let mut typed_args = Vec::with_capacity(args.len());
                let mut param_tys = Vec::with_capacity(args.len());
                for a in args {
                    let ta = self.check_expr(&a.expr, None);
                    param_tys.push(ta.ty.clone());
                    let t = ta.ty.clone();
                    typed_args.push((ta, t));
                }
                let ret_ty = self.subst.fresh_var();
                let eff_id = if self.cur_is_effectful() {
                    self.subst.fresh_effect_row_open(EffectSet::new())
                } else {
                    self.subst.fresh_effect_row_closed(EffectSet::new())
                };
                let fn_ty = Ty::Fn {
                    inout: false,
                    params: param_tys,
                    ret: Box::new(ret_ty.clone()),
                    effect: eff_id,
                };
                let _ = self.subst.unify_exact(&callee_t.ty, &fn_ty);
                TypedExpr {
                    kind: TypedExprKind::CallIndirect {
                        mut_local: None,
                        callee: Box::new(callee_t),
                        args: typed_args,
                    },
                    ty: self.subst.resolve(&ret_ty),
                    span,
                }
            }
            other => {
                self.diags.error(
                    "E_INVALID_CALLEE",
                    format!(
                        "cannot call value of non-function type `{}`",
                        self.subst.format_ty_with_defs(&other, &self.nominal_defs)
                    ),
                    callee_t.span,
                );
                for a in args {
                    let _ = self.check_expr(&a.expr, None);
                }
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                }
            }
        }
    }

    fn check_overloaded_call_candidates(
        &mut self,
        cands: &[FnId],
        name: &str,
        type_args: &[ast::TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        if cands.len() == 1 {
            return self.check_user_fn_call(cands[0], name, type_args, args, span);
        }
        // Multiple overloads in scope: check arg0 ONCE to dispatch via specificity partial order.
        if let Some(a0) = args.first() {
            let a0_t = self.check_expr(&a0.expr, None);
            match self.resolve_fn_overload(cands, &a0_t.ty) {
                overload::OverloadResolution::Unique(chosen) => {
                    return self.check_user_fn_call_inner(
                        chosen,
                        name,
                        type_args,
                        args,
                        Some((&a0.expr, a0_t, a0.is_mut)),
                        span,
                    );
                }
                overload::OverloadResolution::Ambiguous(ambig) => {
                    let list = ambig
                        .iter()
                        .map(|id| {
                            let s = &self.fn_sigs[id.0 as usize];
                            format!("{}::{}", self.module_names[s.module_id.0 as usize], s.name)
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.diags.error(
                        "E_AMBIGUOUS_CALL",
                        format!(
                            "ambiguous call to `{name}` for receiver `{}` (equally specific candidates: {list})",
                            self.subst.format_ty_with_defs(&a0_t.ty, &self.nominal_defs)
                        ),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    };
                }
                overload::OverloadResolution::None => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "no matching overload of `{name}` for argument type `{}`",
                            self.subst.format_ty_with_defs(&a0_t.ty, &self.nominal_defs)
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
        }
        // 0-arg call: pick candidate with 0 params if unique
        let zero_cands: Vec<FnId> = cands
            .iter()
            .copied()
            .filter(|id| self.fn_sigs[id.0 as usize].params.is_empty())
            .collect();
        if zero_cands.len() == 1 {
            return self.check_user_fn_call(zero_cands[0], name, type_args, args, span);
        }
        self.diags.error(
            "E_AMBIGUOUS_CALL",
            format!("ambiguous 0-argument call to `{name}`"),
            span,
        );
        TypedExpr {
            kind: TypedExprKind::UnitLit,
            ty: self.subst.fresh_var(),
            span,
        }
    }

    fn check_call(
        &mut self,
        callee: &ast::Expr,
        type_args: &[ast::TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        // 0. Desugar `f(..., mut base[idx], ...)` when `base` is a user/nominal `IndexMut`
        //    container (e.g., `Vec`, `Map`) into `base.index_modify(idx, fn(mut $slot) { ... })`.
        //    Built-in `Array[T]` / `[T; N]` indexing is handled directly by IR place writeback.
        if let Some((arg_idx, base, index)) = args.iter().enumerate().find_map(|(i, a)| {
            if a.is_mut
                && let ast::ExprKind::Index { receiver, index } = &a.expr.kind
            {
                Some((i, receiver.as_ref(), index.as_ref()))
            } else {
                None
            }
        }) {
            let base_t = self.check_expr(base, None);
            if matches!(self.subst.resolve(&base_t.ty), Ty::Nominal { .. }) {
                let slot_name = format!("$slot_{}", self.alloc_local().0);
                let param = ast::Param {
                    is_mut: true,
                    name: bf_diagnostics::Spanned::new(slot_name.clone(), span),
                    ty: None,
                    span,
                };
                let mut inner_args = args.to_vec();
                inner_args[arg_idx] = ast::CallArg {
                    expr: ast::Expr {
                        kind: ast::ExprKind::Ident(slot_name),
                        span: args[arg_idx].expr.span,
                    },
                    span: args[arg_idx].span,
                    is_mut: true,
                };
                let inner_call = ast::Expr {
                    kind: ast::ExprKind::Call {
                        callee: Box::new(callee.clone()),
                        type_args: type_args.to_vec(),
                        args: inner_args,
                    },
                    span,
                };
                let closure_effect = self.cur_is_effectful().then_some(ast::EffectSpec {
                    explicit_tags: None,
                    span,
                });
                let callback = ast::Expr {
                    kind: ast::ExprKind::Closure {
                        effect: closure_effect,
                        params: vec![param],
                        ret_type: None,
                        body: ast::Block {
                            stmts: vec![],
                            tail_expr: Some(Box::new(inner_call)),
                            span,
                        },
                    },
                    span,
                };
                let call_args = [
                    ast::CallArg {
                        expr: index.clone(),
                        span: index.span,
                        is_mut: false,
                    },
                    ast::CallArg {
                        expr: callback,
                        span,
                        is_mut: false,
                    },
                ];
                return self.check_method_call(
                    base,
                    &bf_diagnostics::Spanned::new("index_modify".into(), span),
                    &[],
                    &call_args,
                    span,
                );
            }
        }

        // 1. Nominal newtype or nominal ADT constructor: `UserId(42)`, `Shape(#Circle(3.0))`, `Box[Int](42)`
        if let ast::ExprKind::TypeRef {
            path,
            type_args: ref_targs,
        } = &callee.kind
        {
            let eff_targs = if !type_args.is_empty() {
                type_args
            } else {
                ref_targs.as_slice()
            };
            return self.check_nominal_tuple_ctor(path, eff_targs, args, span);
        }

        let std_path = match &callee.kind {
            ast::ExprKind::Ident(id) if self.lookup_any_lexical_readonly(id).is_none() => self
                .imported_modules[self.cur_module_id.0 as usize]
                .get(id)
                .cloned(),
            ast::ExprKind::Path(parts) if parts.len() == 3 => Some(parts.clone()),
            ast::ExprKind::Path(parts) if parts.len() == 2 => self.imported_modules
                [self.cur_module_id.0 as usize]
                .get(&parts[0])
                .cloned()
                .map(|mut p| {
                    p.push(parts[1].clone());
                    p
                }),
            _ => None,
        };
        if let Some([std, m, n]) = std_path.as_deref()
            && std == "std"
            && (m == "__os" || !self.mod_by_name.contains_key(&format!("std::{m}")))
        {
            if let Some(call) = self.os_call(m, n, None, args, span) {
                if !type_args.is_empty() {
                    self.diags
                        .error("E_TYPE_ARITY", "OS operations take no type arguments", span);
                }
                return call;
            }
            if m == "io" {
                return self.check_io_call(n, args, span);
            }
            // Avoid reinterpreting an unknown standard operation as an
            // indirect call through its own first-class adapter.
            if matches!(m.as_str(), "net" | "fs" | "proc" | "time" | "rand" | "__os") {
                self.diags.error(
                    "E_UNKNOWN_STD_OP",
                    format!("unknown operation std::{m}::{n}"),
                    span,
                );
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                };
            }
        }
        // 2. Module-qualified calls: `std::io::println(...)`, `std::testing::assert_eq(...)`, `other_mod::foo(...)`
        if let ast::ExprKind::Path(parts) = &callee.kind {
            if parts.len() >= 2 && parts[parts.len() - 2] == "meta" {
                return self.meta_call(parts.last().unwrap(), type_args, args, span);
            }
            if parts.len() >= 2 && parts[parts.len() - 2] == "io" {
                let method = parts.last().unwrap().as_str();
                return self.check_io_call(method, args, span);
            }
            if parts.len() >= 2 && parts[parts.len() - 2] == "testing" {
                let method = parts.last().unwrap().as_str();
                return self.check_testing_call(method, args, span);
            }
            if parts.len() >= 2 {
                let mod_key = parts[..parts.len() - 1].join("::");
                let fn_name = parts.last().unwrap();
                let cands = self.lookup_module_fns(&mod_key, fn_name, callee.span);
                if !cands.is_empty() {
                    return self.check_overloaded_call_candidates(
                        &cands, fn_name, type_args, args, span,
                    );
                }
                if mod_key.starts_with("std::") && self.mod_by_name.contains_key(&mod_key) {
                    self.diags.error(
                        "E_UNKNOWN_STD_OP",
                        format!("unknown operation {mod_key}::{fn_name}"),
                        span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    };
                }
            }
        }

        // 3. Direct identifier call: local/captured closure value, built-in intrinsic, or user function
        if let ast::ExprKind::Ident(name) = &callee.kind {
            // If `name` is bound as a local or captured variable, perform an indirect call!
            // Disambiguate `fns[0](4)` / `fns[i](4)` (which the parser parses as `Call` with 1
            // `type_arg` because `[...]` is immediately followed by `(`) back into `(fns[idx])(args)`!
            if self.lookup_any_lexical_readonly(name).is_some() {
                if !type_args.is_empty() {
                    if type_args.len() == 1
                        && let Some(idx_expr) = type_arg_as_index_expr(&type_args[0])
                    {
                        let indexed = self.check_index_expr(callee, &idx_expr, callee.span);
                        return self.check_indirect_call(indexed, args, span);
                    }
                    self.diags.error(
                        "E_UNSUPPORTED_TYPE_ARGS",
                        "cannot pass explicit type arguments to an indirect function value call",
                        callee.span,
                    );
                }
                let callee_t = self.check_expr(callee, None);
                return self.check_indirect_call(callee_t, args, span);
            }

            // Built-in pure intrinsics: `hash`, `to_str`, `panic`, `bit_*`, `shl`, `shr`.
            match name.as_str() {
                "hash" => {
                    self.reject_mut_args(args);
                    self.check_arity("hash", args.len(), 1, span);
                    if let Some(a) = args.first() {
                        let ta = self.check_expr(&a.expr, None);
                        if let Some(call) =
                            self.interface_call(&a.expr, &ta, "hash", &[], &[], span)
                        {
                            return call;
                        }
                        self.check_not_foreign_opaque_for_op(&ta.ty, span, "E_OPAQUE_HASH", "hash");
                        self.check_not_fn_type_for_op(&ta.ty, span, "hash");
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
                        if let Some(call) =
                            self.interface_call(&a.expr, &ta, "to_str", &[], &[], span)
                        {
                            return call;
                        }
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

            // User-defined function call (including UFCS overload sets!).
            let cands = self.lookup_fn_candidates(name);
            if !cands.is_empty() {
                return self.check_overloaded_call_candidates(&cands, name, type_args, args, span);
            }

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
        }

        // 4. General expression callee (`get_adder(5)(10)`, `(r.cb)(1)`, `obj.fns[0](x)`) -> `CallIndirect`.
        if !type_args.is_empty() {
            if type_args.len() == 1
                && let Some(idx_expr) = type_arg_as_index_expr(&type_args[0])
            {
                let indexed = self.check_index_expr(callee, &idx_expr, callee.span);
                return self.check_indirect_call(indexed, args, span);
            }
            self.diags.error(
                "E_UNSUPPORTED_TYPE_ARGS",
                "cannot pass explicit type arguments to an indirect function value call",
                callee.span,
            );
        }
        let callee_t = self.check_expr(callee, None);
        self.check_indirect_call(callee_t, args, span)
    }

    fn check_nominal_tuple_ctor(
        &mut self,
        path: &[String],
        type_args: &[ast::TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        self.reject_mut_args(args);
        let Some(def_id) = self.lookup_nominal_path(path, span) else {
            self.diags.error(
                "E_UNKNOWN_TYPE",
                format!("unknown nominal type `{}`", path.join("::")),
                span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: self.subst.fresh_var(),
                span,
            };
        };
        if !self.check_nominal_internals_accessible(def_id, span, "construct") {
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: self.subst.fresh_var(),
                span,
            };
        }

        let (nom_args, nom_cargs) = self.split_nominal_type_args(def_id, type_args, span, true);
        let nom_ty = Ty::Nominal {
            def_id,
            args: nom_args.clone(),
            const_args: nom_cargs.clone(),
        };

        let inner_ty = match self.instantiate_nominal_body(def_id, &nom_args, &nom_cargs) {
            NominalBodyKind::Newtype(inner) => inner,
            NominalBodyKind::Adt(arms) => Ty::Variant {
                arms,
                open_var: None,
            },
            NominalBodyKind::Record(_) => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "nominal record `{}` must be constructed with `{} {{ ... }}`, not `(...)`",
                        self.nominal_defs[def_id.0 as usize].name,
                        self.nominal_defs[def_id.0 as usize].name
                    ),
                    span,
                );
                return TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: nom_ty,
                    span,
                };
            }
        };

        if args.len() != 1 {
            self.diags.error(
                "E_ARITY_MISMATCH",
                format!(
                    "nominal constructor `{}` expects 1 argument, found {}",
                    self.nominal_defs[def_id.0 as usize].name,
                    args.len()
                ),
                span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: nom_ty,
                span,
            };
        }

        let val_t = self.check_expr(&args[0].expr, Some(&inner_ty));
        self.coerce_or_error(&val_t.ty, &inner_ty, args[0].span);
        TypedExpr {
            kind: TypedExprKind::WrapNominal {
                inner: Box::new(val_t),
                inner_expected: inner_ty,
            },
            ty: self.subst.resolve(&nom_ty),
            span,
        }
    }

    pub(crate) fn check_user_fn_call(
        &mut self,
        callee_id: FnId,
        name: &str,
        type_args: &[ast::TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        self.check_user_fn_call_inner(callee_id, name, type_args, args, None, span)
    }

    /// Collects `(concrete_effects, has_open_effect_row)` across all `Ty::Fn` arguments passed to an HOF.
    pub(crate) fn collect_fn_arg_effects(
        &self,
        ty: &Ty,
        concrete: &mut EffectSet,
        has_open: &mut bool,
    ) {
        match self.subst.resolve(ty) {
            Ty::Fn {
                inout: _,
                params,
                ret,
                effect,
            } => {
                let (tags, is_open) = self.subst.effect_row_info(effect);
                for t in tags {
                    concrete.insert(t);
                }
                if is_open {
                    *has_open = true;
                }
                for p in params {
                    self.collect_fn_arg_effects(&p, concrete, has_open);
                }
                self.collect_fn_arg_effects(&ret, concrete, has_open);
            }
            Ty::DynArray(i)
            | Ty::Nullable(i)
            | Ty::Array(i, _)
            | Ty::Weak(i)
            | Ty::RawVal(i) => {
                self.collect_fn_arg_effects(&i, concrete, has_open);
            }
            Ty::Tuple(es) => {
                for e in es {
                    self.collect_fn_arg_effects(&e, concrete, has_open);
                }
            }
            Ty::Record { fields, .. } => {
                for rf in fields.values() {
                    self.collect_fn_arg_effects(&rf.ty, concrete, has_open);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn check_user_fn_call_inner(
        &mut self,
        callee_id: FnId,
        name: &str,
        type_args: &[ast::TypeArg],
        args: &[ast::CallArg],
        prechecked_arg0: Option<(&ast::Expr, TypedExpr, bool)>,
        span: Span,
    ) -> TypedExpr {
        let sig = self.fn_sigs[callee_id.0 as usize].clone();
        let caller_is_effectful = self.cur_is_effectful();
        let callee_own_effs = self.fn_own_concrete_effects(callee_id);
        let is_pure_capable_hof =
            sig.is_effectful && !sig.effect_param_vars.is_empty() && callee_own_effs.is_empty();

        if sig.is_effectful && !caller_is_effectful && !is_pure_capable_hof {
            self.diags.error(
                "E_EFFECT_IN_PURE_FN",
                format!(
                    "cannot call `effect fn` `{name}` from pure function `{}`; mark the caller `effect fn`",
                    self.cur_callable_name()
                ),
                span,
            );
        }
        self.record_call_edge(callee_id, span);

        let (callee_params, callee_ret, call_inst) =
            self.instantiate_fn_scheme(callee_id.0 as usize, type_args, span);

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
        let mut prechecked = prechecked_arg0;
        let mut cb_concrete_effs = EffectSet::new();
        let mut cb_has_open = false;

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
                    if let Some(b) = self.lookup_local_for_mutation(var_name, arg_ast.span) {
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
                    mut_local = Some(
                        self.require_mut_receiver(&arg_ast.expr, name, arg_ast.span)
                            .0,
                    );
                }
            } else if arg_ast.is_mut {
                self.diags.error(
                    "E_UNEXPECTED_MUT_ARG",
                    format!(
                        "parameter {} of `{name}` is not `mut`; remove `mut` at call site",
                        idx + 1
                    ),
                    arg_ast.span,
                );
            }

            let ta = if idx == 0 && prechecked.is_some() && !param_is_mut {
                let (_, pre_t, _) = prechecked.take().unwrap();
                pre_t
            } else {
                let _ = prechecked.take();
                let prev_suppress = self.suppress_smart_cast;
                if param_is_mut {
                    self.suppress_smart_cast = true;
                }
                let t = if self.local_inbox(&arg_ast.expr)
                    && matches!(
                        sig.params.get(idx),
                        Some((_, _, false, Ty::Handle(HandleKind::Inbox, ..)))
                    ) {
                    self.check_expr_inner(&arg_ast.expr, expected_ty.as_ref())
                } else {
                    self.check_expr(&arg_ast.expr, expected_ty.as_ref())
                };
                self.suppress_smart_cast = prev_suppress;
                t
            };

            if let Some(id) = mut_local {
                self.smart_casts.invalidate_local(id);
            }

            if is_pure_capable_hof || !sig.effect_param_vars.is_empty() {
                self.collect_fn_arg_effects(&ta.ty, &mut cb_concrete_effs, &mut cb_has_open);
            }

            if let Some(exp) = expected_ty {
                if param_is_mut {
                    if self.unify_types(&ta.ty, &exp, arg_ast.span).is_err() {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!(
                                "`mut` argument type mismatch: expected `{}`, found `{}`",
                                self.subst.format_ty_with_defs(&exp, &self.nominal_defs),
                                self.subst.format_ty_with_defs(&ta.ty, &self.nominal_defs)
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

        if let Some(inst) = &call_inst {
            self.solve_projections(callee_id.0 as usize, inst, span);
        }
        // Higher-order effect polymorphism check & concrete callback effect propagation!
        if !sig.effect_param_vars.is_empty() {
            if !caller_is_effectful && (!cb_concrete_effs.is_empty() || cb_has_open) {
                self.diags.error(
                    "E_EFFECT_IN_PURE_FN",
                    format!(
                        "calling `{name}` with an effectful callback requires an `effect fn` caller"
                    ),
                    span,
                );
            }
            for tag in cb_concrete_effs {
                self.record_direct_effect(tag);
            }
        }

        TypedExpr {
            kind: TypedExprKind::Call {
                callee: callee_id,
                callee_name: name.to_string(),
                args: typed_args,
                call_inst,
            },
            ty: self.subst.resolve(&callee_ret),
            span,
        }
    }

    fn check_method_call(
        &mut self,
        receiver: &ast::Expr,
        method: &bf_diagnostics::Spanned<String>,
        type_args: &[ast::TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        // 1. Associated type calls: `Vec.new[Int]()`, `Bytes.from(s)`, `User.from_id(1)`, `Matrix[Int, 2, 2].zero()`.
        //    Note: uppercase `const` items (`MAGIC_BYTES.len()`) and `const N` params (`N.to_str()`)
        //    also parse as `TypeRef`, so let them fall through to normal value method dispatch!
        if let ast::ExprKind::TypeRef {
            path,
            type_args: recv_targs,
        } = &receiver.kind
        {
            let is_const_value = recv_targs.is_empty()
                && ((path.len() == 1 && self.type_param_scope.const_vars.contains_key(&path[0]))
                    || self.resolve_const_path(path, receiver.span).is_some());
            if !is_const_value {
                let combined_targs = if !type_args.is_empty() {
                    type_args
                } else {
                    recv_targs.as_slice()
                };
                if let Some(key) = path.last()
                    && self.interfaces.defs.contains_key(key)
                    && let Some(result) =
                        self.qualified_method(key, &method.node, combined_targs, args, span)
                {
                    return result;
                }
                if method.node == "from"
                    && args.len() == 1
                    && self.interfaces.heads.iter().any(|h| h.interface == "From")
                    && (path == &["Str"]
                        || self
                            .lookup_nominal_path_readonly(self.cur_module_id, path)
                            .is_some_and(|def_id| {
                                let d = &self.nominal_defs[def_id.0 as usize];
                                combined_targs.len() == d.explicit_params.len()
                            }))
                {
                    let target = ast::TypeArg::Type(ast::TypeExpr {
                        kind: ast::TypeExprKind::Named {
                            path: path.clone(),
                            args: combined_targs.to_vec(),
                        },
                        span: receiver.span,
                    });
                    if let Some(result) = self.qualified_method("From", "to", &[target], args, span)
                    {
                        return result;
                    }
                }
                return self.check_assoc_call(path, combined_targs, method, args, span);
            }
        }

        // 2. Module-qualified call: `io.println(...)`, `testing.assert_eq(...)`, `other_mod.make_acc(...)`.
        if let ast::ExprKind::Ident(mod_name) = &receiver.kind
            && self.lookup_any_lexical_readonly(mod_name).is_none()
        {
            if let Some(path) = self.imported_modules[self.cur_module_id.0 as usize]
                .get(mod_name)
                .cloned()
            {
                if path == ["std", "meta"] {
                    return self.meta_call(&method.node, type_args, args, span);
                }
                if path.len() == 2
                    && path[0] == "std"
                    && (path[1] == "__os"
                        || !self.mod_by_name.contains_key(&format!("std::{}", path[1])))
                    && let Some(call) = self.os_call(&path[1], &method.node, None, args, span)
                {
                    if !type_args.is_empty() {
                        self.diags.error(
                            "E_TYPE_ARITY",
                            "OS operations take no type arguments",
                            span,
                        );
                    }
                    return call;
                }
                if path == ["std", "io"] {
                    return self.check_io_call(&method.node, args, span);
                }
                if path == ["std", "testing"] {
                    return self.check_testing_call(&method.node, args, span);
                }
            }
            let cands = self.lookup_module_fns(mod_name, &method.node, span);
            if !cands.is_empty() {
                return self.check_overloaded_call_candidates(
                    &cands,
                    &method.node,
                    type_args,
                    args,
                    span,
                );
            }
            if let Some(src_mod) = self.resolve_module_prefix(mod_name)
                && self.module_names[src_mod.0 as usize].starts_with("std::")
            {
                self.diags.error(
                    "E_UNKNOWN_STD_OP",
                    format!(
                        "unknown operation {}::{}",
                        self.module_names[src_mod.0 as usize], method.node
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

        // Check `receiver` ONCE for all value-method dispatch tiers!
        let recv = self.check_expr_inner(receiver, None);
        if matches!(method.node.as_str(), "map" | "filter" | "fold")
            && matches!(self.subst.resolve(&recv.ty), Ty::Var(_))
        {
            if let Some(&hint) = self.collection_hints.get(&method.span) {
                let shape = match hint {
                    CollectionHint::FixedArray(n) => {
                        Ty::Array(Box::new(self.subst.fresh_var()), ConstDim::Concrete(n))
                    }
                    CollectionHint::DynArray => Ty::DynArray(Box::new(self.subst.fresh_var())),
                    CollectionHint::Nominal(def_id) => Ty::Nominal {
                        def_id,
                        args: vec![self.subst.fresh_var()],
                        const_args: Vec::new(),
                    },
                };
                self.coerce_or_error(&recv.ty, &shape, receiver.span);
            } else {
                self.pending_collections
                    .push((method.span, recv.ty.clone()));
            }
        }
        if let Some(sites) = &mut self.audit_receivers {
            let tag = match self.subst.resolve(&recv.ty) {
                Ty::Handle(HandleKind::File, ..) => "fs",
                Ty::Handle(HandleKind::ChildProcess, ..) => "proc",
                Ty::Handle(
                    HandleKind::TcpStream | HandleKind::UdpSocket | HandleKind::TcpListener,
                    ..,
                ) => "net",
                Ty::Handle(..) => "conc",
                Ty::Var(_) => "",
                _ => "user",
            };
            if !tag.is_empty() {
                sites.insert(method.span.start, tag);
            }
        }
        if let Some(call) = self.os_call("", &method.node, Some(&recv), args, span) {
            if !type_args.is_empty() {
                self.diags
                    .error("E_TYPE_ARITY", "OS operations take no type arguments", span);
            }
            return call;
        }
        if let Some(call) = self.concurrent_method(&recv, &method.node, type_args, args, span) {
            return call;
        }

        // A user-defined Index read is a value. A nested mutation instead
        // passes a single in-out callback to the matching IndexMut operation.
        if let ast::ExprKind::Index {
            receiver: base,
            index,
        } = &receiver.kind
            && let TypedExprKind::Call {
                callee,
                args: read_args,
                ..
            } = &recv.kind
            && self
                .interfaces
                .methods
                .get(&(callee.0 as usize))
                .is_some_and(|m| m.name == "index")
            && let Some(parent) = read_args.first()
            && (matches!(
                method.node.as_str(),
                "push"
                    | "pop"
                    | "swap_remove"
                    | "clear"
                    | "insert"
                    | "remove"
                    | "write"
                    | "append"
                    | "truncate"
                    | "shrink_to_fit"
            ) || self.interfaces.methods.values().any(|m| {
                m.name == method.node && m.contract.params.first().is_some_and(|p| p.is_mut)
            }) || self
                .lookup_fn_candidates_for_receiver(&method.node, &recv.ty)
                .iter()
                .any(|id| {
                    self.fn_sigs[id.0 as usize]
                        .params
                        .first()
                        .is_some_and(|(_, _, is_mut, _)| *is_mut)
                }))
        {
            let slot_name = format!("$slot_{}", self.alloc_local().0);
            let param = ast::Param {
                is_mut: true,
                name: bf_diagnostics::Spanned::new(slot_name.clone(), span),
                ty: None,
                span,
            };
            let slot = ast::Expr {
                kind: ast::ExprKind::Ident(slot_name),
                span,
            };
            let inner = ast::Expr {
                kind: ast::ExprKind::MethodCall {
                    receiver: Box::new(slot),
                    method: method.clone(),
                    type_args: type_args.to_vec(),
                    args: args.to_vec(),
                },
                span,
            };
            let body = ast::Block {
                stmts: vec![],
                tail_expr: Some(Box::new(inner)),
                span,
            };
            let closure_effect = self.cur_is_effectful().then_some(ast::EffectSpec {
                explicit_tags: None,
                span,
            });
            let callback = ast::Expr {
                kind: ast::ExprKind::Closure {
                    effect: closure_effect,
                    params: vec![param],
                    ret_type: None,
                    body,
                },
                span,
            };
            let call_args = [
                ast::CallArg {
                    expr: *index.clone(),
                    span: index.span,
                    is_mut: false,
                },
                ast::CallArg {
                    expr: callback,
                    span,
                    is_mut: false,
                },
            ];
            if matches!(base.kind, ast::ExprKind::Index { .. }) {
                return self.check_method_call(
                    base,
                    &bf_diagnostics::Spanned::new("index_modify".into(), span),
                    &[],
                    &call_args,
                    span,
                );
            }
            if let Some(result) =
                self.interface_call(base, &parent.expr, "index_modify", &[], &call_args, span)
            {
                return result;
            }
            self.diags
                .error("E_INDEX_MUT", "nested mutation requires IndexMut", span);
        }

        // 3. Tier 1 (`LANGUAGE.md §3.6`): Callable record field (`obj.callback(x)`).
        if type_args.is_empty()
            && let Some(fn_ty) = self.probe_callable_record_field(&recv.ty, &method.node)
        {
            let field_expr = TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    receiver: Box::new(recv),
                    field: method.node.clone(),
                },
                ty: fn_ty,
                span: method.span,
            };
            return self.check_indirect_call(field_expr, args, span);
        }

        // 4. Built-in explicit downcasts: `x.trunc_to_<prim>()` and `x.try_to_<int>()`.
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

        if let Some(suffix) = method.node.strip_prefix("try_to_")
            && suffix != "array"
        {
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

        if let Some(call) =
            self.interface_call(receiver, &recv, &method.node, type_args, args, span)
        {
            return call;
        }
        // 5. Built-in methods (`.to_str()`, `.hash()`, `.inner()`, `Str`/`Bytes`/`Vec`/`Map`/`RawVal`/`Array`/`Range`/Iterators).
        let recv_ty_for_err = recv.ty.clone();
        if let Some(res) =
            self.check_builtin_method(receiver, recv.clone(), method, type_args, args, span)
        {
            return res;
        }

        // 6. Uniform Function Call Syntax (UFCS) with cross-module overload resolution (`LANGUAGE.md §3.6`).
        let cands = self.lookup_fn_candidates_for_receiver(&method.node, &recv.ty);
        if !cands.is_empty() {
            match self.resolve_fn_overload(&cands, &recv.ty) {
                overload::OverloadResolution::Unique(callee_id) => {
                    let first_is_mut = self.fn_sigs[callee_id.0 as usize]
                        .params
                        .first()
                        .is_some_and(|(_, _, m, _)| *m);
                    let mut full_args = Vec::with_capacity(1 + args.len());
                    full_args.push(ast::CallArg {
                        is_mut: first_is_mut,
                        expr: receiver.clone(),
                        span: receiver.span,
                    });
                    full_args.extend_from_slice(args);
                    return self.check_user_fn_call_inner(
                        callee_id,
                        &method.node,
                        type_args,
                        &full_args,
                        Some((receiver, recv, first_is_mut)),
                        span,
                    );
                }
                overload::OverloadResolution::Ambiguous(ambig) => {
                    let list = ambig
                        .iter()
                        .map(|id| {
                            let s = &self.fn_sigs[id.0 as usize];
                            format!("{}::{}", self.module_names[s.module_id.0 as usize], s.name)
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.diags.error(
                        "E_AMBIGUOUS_CALL",
                        format!(
                            "ambiguous UFCS call `.{}()` on `{}` (equally specific candidates: {list})",
                            method.node,
                            self.subst
                                .format_ty_with_defs(&recv_ty_for_err, &self.nominal_defs)
                        ),
                        method.span,
                    );
                    return TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: self.subst.fresh_var(),
                        span,
                    };
                }
                overload::OverloadResolution::None => {
                    // Single candidate: let `check_user_fn_call_inner` perform coercion (e.g. widening/nullable) or report type mismatch.
                    if cands.len() == 1 {
                        let callee_id = cands[0];
                        let first_is_mut = self.fn_sigs[callee_id.0 as usize]
                            .params
                            .first()
                            .is_some_and(|(_, _, m, _)| *m);
                        let mut full_args = Vec::with_capacity(1 + args.len());
                        full_args.push(ast::CallArg {
                            is_mut: first_is_mut,
                            expr: receiver.clone(),
                            span: receiver.span,
                        });
                        full_args.extend_from_slice(args);
                        return self.check_user_fn_call_inner(
                            callee_id,
                            &method.node,
                            type_args,
                            &full_args,
                            Some((receiver, recv, first_is_mut)),
                            span,
                        );
                    }
                }
            }
        }

        self.diags.error(
            "E_UNKNOWN_METHOD",
            format!(
                "no method `{}` found on type `{}`",
                method.node,
                self.subst
                    .format_ty_with_defs(&recv_ty_for_err, &self.nominal_defs)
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
        if !self.cur_is_effectful() {
            self.diags.error(
                "E_EFFECT_IN_PURE_FN",
                format!(
                    "calling `io.{method}` requires effect `io`, which is not allowed in pure function `{}`; mark signature `effect fn`",
                    self.cur_callable_name()
                ),
                span,
            );
        }
        self.record_direct_effect(EffectTag::Io);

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
                        format!(
                            "`io.exit` expects 1 integer exit code (0..=99), found {}",
                            args.len()
                        ),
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

    /// Preserved Sprint 1 fast-path for simple 2-arm `[#Ok(T) | #Overflow]` matches (goldens!).
    pub(crate) fn check_checked_overflow_match(
        &mut self,
        scrut_t: TypedExpr,
        arms: &[ast::MatchArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let Ty::CheckedOverflow(ok_ty) = self.subst.resolve(&scrut_t.ty) else {
            unreachable!();
        };
        let mut ok_binding: Option<(LocalId, String, Ty)> = None;
        let mut ok_body: Option<TypedExpr> = None;
        let mut overflow_body: Option<TypedExpr> = None;

        for arm in arms {
            if let ast::PatternKind::Tag { name, args } = &arm.pattern.kind {
                if name == "Ok" {
                    self.push_scope();
                    if let Some(p) = args.first() {
                        if let ast::PatternKind::Binding { is_mut, name: bname } = &p.kind {
                            let id = self.alloc_local_binding(
                                bname.clone(),
                                *is_mut,
                                (*ok_ty).clone(),
                                p.span,
                            );
                            ok_binding = Some((id, bname.clone(), (*ok_ty).clone()));
                        }
                    }
                    ok_body = Some(self.check_expr(&arm.body, expected));
                    self.pop_scope();
                } else if name == "Overflow" {
                    overflow_body = Some(self.check_expr(&arm.body, expected));
                }
            }
        }

        if ok_body.is_none() || overflow_body.is_none() {
            self.diags.error(
                "E_NON_EXHAUSTIVE_MATCH",
                "non-exhaustive `match`: must handle both `#Ok(..)` and `#Overflow`",
                span,
            );
        }
        let ok_b = ok_body.unwrap_or_else(|| TypedExpr {
            kind: TypedExprKind::UnitLit,
            ty: Ty::unit(),
            span,
        });
        let ov_b = overflow_body.unwrap_or_else(|| TypedExpr {
            kind: TypedExprKind::UnitLit,
            ty: Ty::unit(),
            span,
        });
        let joined = self.join_types(&ok_b.ty, &ov_b.ty, span);
        TypedExpr {
            kind: TypedExprKind::MatchChecked {
                scrutinee: Box::new(scrut_t),
                ok_binding,
                ok_body: Box::new(ok_b),
                overflow_body: Box::new(ov_b),
            },
            ty: joined,
            span,
        }
    }

    // =========================================================================
    // Unification (with Nominal-to-Row Matching & Lacks Enforcement), Coercion & Join
    // =========================================================================

    pub(crate) fn unify_types(&mut self, a: &Ty, b: &Ty, span: Span) -> Result<Ty, ()> {
        let ra = self.subst.resolve(a);
        let rb = self.subst.resolve(b);
        if ra == rb {
            return Ok(ra);
        }
        match (&ra, &rb) {
            (
                Ty::Nominal {
                    def_id,
                    args,
                    const_args,
                },
                Ty::Record {
                    fields,
                    tail: Some(rid),
                },
            )
            | (
                Ty::Record {
                    fields,
                    tail: Some(rid),
                },
                Ty::Nominal {
                    def_id,
                    args,
                    const_args,
                },
            ) => self.unify_nominal_with_open_row(*def_id, args, const_args, fields, *rid, span),
            (
                Ty::Record {
                    fields: fa,
                    tail: ta,
                },
                Ty::Record {
                    fields: fb,
                    tail: tb,
                },
            ) => match self
                .subst
                .unify_records(fa.clone(), *ta, fb.clone(), *tb)
            {
                Ok(u) => Ok(u),
                Err(RowUnifyErr::LacksViolation(f)) => {
                    self.diags.error(
                        "E_ROW_LACKS",
                        format!("row lacks constraint violated: duplicate field `{f}`"),
                        span,
                    );
                    Err(())
                }
                Err(RowUnifyErr::MissingField(_))
                | Err(RowUnifyErr::FieldType(_))
                | Err(RowUnifyErr::InfiniteRow) => Err(()),
            },
            _ => self.subst.unify_exact(&ra, &rb),
        }
    }

    fn unify_nominal_with_open_row(
        &mut self,
        def_id: NominalDefId,
        args: &[Ty],
        const_args: &[ConstDim],
        row_fields: &BTreeMap<String, RecordFieldTy>,
        row_tail: u32,
        span: Span,
    ) -> Result<Ty, ()> {
        if !self.check_nominal_row_accessible(def_id, span) {
            return Err(());
        }
        let NominalBodyKind::Record(nom_fields) =
            self.instantiate_nominal_body(def_id, args, const_args)
        else {
            return Err(());
        };
        let root = self.subst.find_record_row(row_tail);
        let lacks = self.subst.record_row_lacks(root);

        for (n_name, _) in &nom_fields {
            if !row_fields.contains_key(n_name) && lacks.contains(n_name) {
                self.diags.error(
                    "E_ROW_LACKS",
                    format!(
                        "row lacks constraint violated: `{}` already contains field `{n_name}`",
                        self.nominal_defs[def_id.0 as usize].name
                    ),
                    span,
                );
                return Err(());
            }
        }

        for (req_name, req_rf) in row_fields {
            if let Some((_, nom_rf)) = nom_fields.iter().find(|(n, _)| n == req_name) {
                if self.subst.unify_record_field(req_rf, nom_rf).is_err() {
                    return Err(());
                }
            } else if !req_rf.optional {
                return Err(());
            }
        }

        let nom_fields_map: BTreeMap<String, RecordFieldTy> = nom_fields.into_iter().collect();
        self.subst.record_rows.insert(
            root,
            RecordRowState::Nominal {
                def_id,
                args: args.to_vec(),
                const_args: const_args.to_vec(),
                fields: nom_fields_map,
            },
        );
        Ok(Ty::Nominal {
            def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        })
    }

    pub(crate) fn is_never(&self, ty: &Ty) -> bool {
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

    pub(crate) fn ensure_int(&mut self, ty: &Ty, span: Span) {
        match self.subst.resolve(ty) {
            Ty::Concrete(HirType::Int(_) | HirType::Never) | Ty::IntLit(_) | Ty::Var(_) => {}
            other => {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "expected integer type, found `{}`",
                        self.subst.format_ty_with_defs(&other, &self.nominal_defs)
                    ),
                    span,
                );
            }
        }
    }

    /// Site-local coercion check: `Never -> T`, `T -> T?`, function effect subtyping,
    /// variant subtyping, non-opaque nominal-to-row matching, lossless numeric widening, or exact unification.
    pub(crate) fn coerce_or_error(&mut self, from: &Ty, to: &Ty, span: Span) {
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
        // Function effect subtyping: `fn(A) -> B <: effect<io> fn(A) -> B <: effect fn(A) -> B`.
        if let (
            Ty::Fn {
                inout: mfp,
                params: fp,
                ret: fr,
                effect: fe,
            },
            Ty::Fn {
                inout: mtp,
                params: tp,
                ret: tr,
                effect: te,
            },
        ) = (&f, &t)
        {
            if mfp != mtp || fp.len() != tp.len() {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "function arity mismatch: expected `{}`, found `{}`",
                        self.subst.format_ty_with_defs(&t, &self.nominal_defs),
                        self.subst.format_ty_with_defs(&f, &self.nominal_defs)
                    ),
                    span,
                );
                return;
            }
            for (a, b) in fp.iter().zip(tp.iter()) {
                if self.unify_types(a, b, span).is_err() {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!(
                            "function parameter mismatch: expected `{}`, found `{}`",
                            self.subst.format_ty_with_defs(&t, &self.nominal_defs),
                            self.subst.format_ty_with_defs(&f, &self.nominal_defs)
                        ),
                        span,
                    );
                    return;
                }
            }
            self.coerce_or_error(fr, tr, span);
            if self.subst.unify_effect_sub(*fe, *te).is_err() {
                self.diags.error(
                    "E_EFFECT_IN_PURE_FN",
                    format!(
                        "function effect mismatch: expected `{}`, found `{}`",
                        self.subst.format_ty_with_defs(&t, &self.nominal_defs),
                        self.subst.format_ty_with_defs(&f, &self.nominal_defs)
                    ),
                    span,
                );
            }
            return;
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
                    if fp.len() != tp.len() {
                        ok = false;
                    } else {
                        for (a, b) in fp.iter().zip(tp.iter()) {
                            self.coerce_or_error(a, b, span);
                        }
                    }
                } else if let Some(oid) = to_open {
                    if self
                        .subst
                        .add_open_variant_arm(*oid, tag.clone(), fp.clone())
                        .is_err()
                    {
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
                        self.subst.format_ty_with_defs(&t, &self.nominal_defs),
                        self.subst.format_ty_with_defs(&f, &self.nominal_defs)
                    ),
                    span,
                );
            }
            return;
        }
        if let (Ty::CheckedOverflow(fi), Ty::Variant { arms: ta, open_var }) = (&f, &t) {
            let mut fa = BTreeMap::new();
            fa.insert("Ok".to_string(), vec![(**fi).clone()]);
            fa.insert("Overflow".to_string(), Vec::new());
            let f_var = Ty::Variant {
                arms: fa,
                open_var: None,
            };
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
        let before_errs = self.diags.items().len();
        if self.unify_types(&f, &t, span).is_err() && self.diags.items().len() == before_errs {
            self.diags.error(
                "E_TYPE_MISMATCH",
                format!(
                    "type mismatch: expected `{}`, found `{}`",
                    self.subst.format_ty_with_defs(&t, &self.nominal_defs),
                    self.subst.format_ty_with_defs(&f, &self.nominal_defs)
                ),
                span,
            );
        }
    }

    pub(crate) fn join_types(&mut self, a: &Ty, b: &Ty, span: Span) -> Ty {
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
                    if pa.len() != pb.len() {
                        self.diags.error(
                            "E_TYPE_MISMATCH",
                            format!("conflicting payload arity for variant tag `#{tag}`"),
                            span,
                        );
                    } else {
                        let mut jp = Vec::with_capacity(pa.len());
                        for (ta, tb) in pa.iter().zip(pb.iter()) {
                            jp.push(self.join_types(ta, tb, span));
                        }
                        merged.insert(tag.clone(), jp);
                    }
                } else {
                    merged.insert(tag.clone(), pb.clone());
                }
            }
            // Prefer keeping a narrowed variant row var (if either branch is narrowed) so
            // `match res { #Empty => #Ok(8080), other => other }` keeps `#Empty` eliminated!
            let final_open = match (oa, ob) {
                (Some(id_a), Some(id_b)) => {
                    let ra = self.subst.find_variant_row(*id_a);
                    let rb = self.subst.find_variant_row(*id_b);
                    let a_narrow = self.subst.variant_narrow_links.contains_key(&ra);
                    let b_narrow = self.subst.variant_narrow_links.contains_key(&rb);
                    let keep = if b_narrow && !a_narrow { rb } else { ra };
                    let other = if keep == ra { rb } else { ra };
                    self.subst.variant_rows.insert(
                        keep,
                        VariantRowState::Open {
                            arms: merged.clone(),
                        },
                    );
                    if other != keep {
                        self.subst
                            .variant_rows
                            .insert(other, VariantRowState::Link(keep));
                    }
                    Some(keep)
                }
                (Some(id), None) | (None, Some(id)) => {
                    let r = self.subst.find_variant_row(*id);
                    self.subst.variant_rows.insert(
                        r,
                        VariantRowState::Open {
                            arms: merged.clone(),
                        },
                    );
                    Some(r)
                }
                (None, None) => None,
            };
            return Ty::Variant {
                arms: merged,
                open_var: final_open,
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
        let before_errs = self.diags.items().len();
        if let Ok(u) = self.unify_types(&ra, &rb, span) {
            u
        } else {
            if self.diags.items().len() == before_errs {
                self.diags.error(
                    "E_TYPE_MISMATCH",
                    format!(
                        "incompatible types `{}` and `{}`",
                        self.subst.format_ty_with_defs(&ra, &self.nominal_defs),
                        self.subst.format_ty_with_defs(&rb, &self.nominal_defs)
                    ),
                    span,
                );
            }
            ra
        }
    }

    fn join_numeric(&mut self, a: &Ty, b: &Ty, span: Span) -> Ty {
        let joined = self.join_types(a, b, span);
        self.ensure_numeric(&joined, span);
        joined
    }

    pub(crate) fn wrap_widen(&self, expr: HirExpr, target: &HirType) -> HirExpr {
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

    pub(crate) fn build_int_lit_expr(
        &mut self,
        neg: bool,
        raw: u128,
        ty: &HirType,
        span: Span,
    ) -> HirExpr {
        let kind = self.validate_int_literal(neg, raw, ty, span);
        HirExpr {
            kind,
            ty: ty.clone(),
            span,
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

#[derive(Default)]
struct CalledRefs {
    meta_modules: HashSet<String>,
    idents: HashSet<String>,
    qualified: Vec<(String, String)>,
    assoc: Vec<(Vec<String>, String)>,
}

fn collect_called_refs_in_block(block: &ast::Block, out: &mut CalledRefs) {
    for s in &block.stmts {
        match &s.kind {
            ast::StmtKind::Let { value, .. }
            | ast::StmtKind::Assign { value, .. }
            | ast::StmtKind::Expr(value) => collect_called_refs_in_expr(value, out),
            ast::StmtKind::While { cond, body } => {
                collect_called_refs_in_expr(cond, out);
                collect_called_refs_in_block(body, out);
            }
            ast::StmtKind::WhileLet {
                scrutinee, body, ..
            } => {
                collect_called_refs_in_expr(scrutinee, out);
                collect_called_refs_in_block(body, out);
            }
            ast::StmtKind::For { iter, body, .. } => {
                collect_called_refs_in_expr(iter, out);
                collect_called_refs_in_block(body, out);
            }
        }
    }
    if let Some(t) = &block.tail_expr {
        collect_called_refs_in_expr(t, out);
    }
}

fn collect_called_refs_in_expr(expr: &ast::Expr, out: &mut CalledRefs) {
    // Static visitors are specialized after inference. Treating their identifiers
    // as calls here creates artificial recursion and prevents generalization.
    let operation = match &expr.kind {
        ast::ExprKind::MethodCall { receiver, method, args, .. }
            if matches!(&receiver.kind, ast::ExprKind::Ident(m) if out.meta_modules.contains(m)) =>
        {
            Some((method.node.as_str(), args))
        }
        ast::ExprKind::Call { callee, args, .. } => match &callee.kind {
            ast::ExprKind::Path(path) if path.len() >= 2 && path[path.len() - 2] == "meta" => {
                Some((path.last().unwrap().as_str(), args))
            }
            _ => None,
        },
        _ => None,
    };
    if let Some((name, args)) = operation {
        let count = meta::reflection_arity(name).map_or(args.len(), |(values, _)| values);
        for arg in args.iter().take(count) {
            collect_called_refs_in_expr(&arg.expr, out);
        }
        return;
    }
    match &expr.kind {
        ast::ExprKind::Ident(n) => {
            out.idents.insert(n.clone());
        }
        ast::ExprKind::Path(ps) if ps.len() >= 2 => {
            out.qualified
                .push((ps[..ps.len() - 1].join("::"), ps.last().unwrap().clone()));
        }
        ast::ExprKind::Call { callee, args, .. } => {
            collect_called_refs_in_expr(callee, out);
            for a in args {
                collect_called_refs_in_expr(&a.expr, out);
            }
        }
        ast::ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        }
        | ast::ExprKind::OptMethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            match &receiver.kind {
                ast::ExprKind::TypeRef { path, .. } => {
                    out.assoc.push((path.clone(), method.node.clone()));
                }
                ast::ExprKind::Ident(m) => {
                    out.qualified.push((m.clone(), method.node.clone()));
                    out.idents.insert(method.node.clone());
                }
                _ => {
                    out.idents.insert(method.node.clone());
                }
            }
            collect_called_refs_in_expr(receiver, out);
            for a in args {
                collect_called_refs_in_expr(&a.expr, out);
            }
        }
        ast::ExprKind::FieldAccess { receiver, field } => {
            match &receiver.kind {
                ast::ExprKind::TypeRef { path, .. } => {
                    out.assoc.push((path.clone(), field.node.clone()));
                }
                ast::ExprKind::Ident(m) => {
                    out.qualified.push((m.clone(), field.node.clone()));
                }
                _ => {}
            }
            collect_called_refs_in_expr(receiver, out);
        }
        ast::ExprKind::Unary { expr: e, .. }
        | ast::ExprKind::Try(e)
        | ast::ExprKind::TupleIndex { receiver: e, .. }
        | ast::ExprKind::OptFieldAccess { receiver: e, .. }
        | ast::ExprKind::OptTupleIndex { receiver: e, .. }
        | ast::ExprKind::ArrayRepeat { elem: e, .. } => collect_called_refs_in_expr(e, out),
        ast::ExprKind::Binary { lhs, rhs, .. }
        | ast::ExprKind::Coalesce { lhs, rhs }
        | ast::ExprKind::Index {
            receiver: lhs,
            index: rhs,
        } => {
            collect_called_refs_in_expr(lhs, out);
            collect_called_refs_in_expr(rhs, out);
        }
        ast::ExprKind::Range { start, end, .. } => {
            if let Some(s) = start {
                collect_called_refs_in_expr(s, out);
            }
            if let Some(e) = end {
                collect_called_refs_in_expr(e, out);
            }
        }
        ast::ExprKind::Tag { args, .. }
        | ast::ExprKind::TupleLit(args)
        | ast::ExprKind::ArrayLit(args) => {
            for a in args {
                collect_called_refs_in_expr(a, out);
            }
        }
        ast::ExprKind::RecordLit { base, fields }
        | ast::ExprKind::NominalRecordLit { base, fields, .. } => {
            if let Some(b) = base {
                collect_called_refs_in_expr(b, out);
            }
            for f in fields {
                collect_called_refs_in_expr(&f.value, out);
            }
        }
        ast::ExprKind::InterpStr(parts) => {
            for p in parts {
                if let ast::InterpPart::Expr(e) = p {
                    collect_called_refs_in_expr(e, out);
                }
            }
        }
        ast::ExprKind::Spawn { capacity, body, .. } => {
            if let Some(cap) = capacity {
                collect_called_refs_in_expr(cap, out);
            }
            collect_called_refs_in_block(body, out);
        }
        ast::ExprKind::Block(b)
        | ast::ExprKind::Loop { body: b }
        | ast::ExprKind::Closure { body: b, .. } => {
            collect_called_refs_in_block(b, out);
        }
        ast::ExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            collect_called_refs_in_expr(cond, out);
            collect_called_refs_in_block(then_block, out);
            if let Some(el) = else_branch {
                collect_called_refs_in_expr(el, out);
            }
        }
        ast::ExprKind::IfLet {
            scrutinee,
            then_block,
            else_branch,
            ..
        } => {
            collect_called_refs_in_expr(scrutinee, out);
            collect_called_refs_in_block(then_block, out);
            if let Some(el) = else_branch {
                collect_called_refs_in_expr(el, out);
            }
        }
        ast::ExprKind::Match { scrutinee, arms } => {
            collect_called_refs_in_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_called_refs_in_expr(g, out);
                }
                collect_called_refs_in_expr(&arm.body, out);
            }
        }
        ast::ExprKind::Break { value } | ast::ExprKind::Return { value } => {
            if let Some(v) = value {
                collect_called_refs_in_expr(v, out);
            }
        }
        _ => {}
    }
}

fn const_expr_to_ast_expr(ce: &ast::ConstExpr) -> ast::Expr {
    let kind = match &ce.kind {
        ast::ConstExprKind::IntLit(v) => ast::ExprKind::IntLit(*v),
        ast::ConstExprKind::Path(p) if p.len() == 1 => ast::ExprKind::Ident(p[0].clone()),
        ast::ConstExprKind::Path(p) => ast::ExprKind::Path(p.clone()),
        ast::ConstExprKind::Unary { op, expr } => ast::ExprKind::Unary {
            op: *op,
            expr: Box::new(const_expr_to_ast_expr(expr)),
        },
        ast::ConstExprKind::Binary { op, lhs, rhs } => ast::ExprKind::Binary {
            op: *op,
            lhs: Box::new(const_expr_to_ast_expr(lhs)),
            rhs: Box::new(const_expr_to_ast_expr(rhs)),
        },
    };
    ast::Expr {
        kind,
        span: ce.span,
    }
}

fn type_arg_as_index_expr(ta: &ast::TypeArg) -> Option<ast::Expr> {
    match ta {
        ast::TypeArg::Const(ce) => Some(const_expr_to_ast_expr(ce)),
        ast::TypeArg::Type(te) => {
            if let ast::TypeExprKind::Named { path, args } = &te.kind
                && args.is_empty()
            {
                let kind = if path.len() == 1 {
                    ast::ExprKind::Ident(path[0].clone())
                } else {
                    ast::ExprKind::Path(path.clone())
                };
                return Some(ast::Expr {
                    kind,
                    span: te.span,
                });
            }
            None
        }
        ast::TypeArg::EffectRow { .. } => None,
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
        assert!(
            !diags.has_errors(),
            "parse failed:\n{}",
            diags.render_all(&db)
        );
        let hir = check_program(&ast, &mut diags);
        (hir, diags, db)
    }

    fn check_two_modules(
        mod_a: (&str, &str),
        mod_b: (&str, &str),
    ) -> (HirProgram, DiagnosticBag, SourceDb) {
        let mut db = SourceDb::new();
        let id_a = db.add_str(&format!("{}.bf", mod_a.0), mod_a.1);
        let id_b = db.add_str(&format!("{}.bf", mod_b.0), mod_b.1);
        let mut diags = DiagnosticBag::new();
        let ast_a = parse_source(&db, id_a, &mut diags);
        let ast_b = parse_source(&db, id_b, &mut diags);
        assert!(
            !diags.has_errors(),
            "parse failed:\n{}",
            diags.render_all(&db)
        );
        let hir = check_modules(
            &[
                ModuleInput {
                    name: mod_a.0.to_string(),
                    program: &ast_a,
                },
                ModuleInput {
                    name: mod_b.0.to_string(),
                    program: &ast_b,
                },
            ],
            &mut diags,
        );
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
        let (_, diags, db) = check(
            r#"
use std::testing
use std::collections::{Vec, Map}
use std::mem::RawVal

fn parse_and_build_packet(raw: Array[u8]) -> [#Ok(Array[u8]) | #InvalidUtf8(usize)] {
    let title = Str.from_utf8(raw.slice(0..raw.len()))?
    #Ok(title.as_bytes())
}

effect fn test_fbip_and_stats() {
    let stats = testing.rc_stats(effect fn() {
        let mut a = Array.new[Int](4, 0)
        a[0] = 1
        a[1] = 2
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
        let (_, diags1, _) = check(
            r#"
fn swap_arrs(mut a: Array[Int], mut b: Array[Int]) {}
fn bad() {
    let mut v = Array.empty[Int]()
    swap_arrs(mut v, mut v)
}
"#,
        );
        assert!(diags1.items().iter().any(|d| d.code == "E_MUT_ALIAS"));

        let (_, diags2, _) = check(
            r#"
fn take(mut b: Array[Int], n: Int) {}
fn bad() {
    let mut b = Array.new[Int](2, 0)
    take(mut b, { b[0] = 1; 0 })
}
"#,
        );
        assert!(diags2.items().iter().any(|d| d.code == "E_MUT_ALIAS"));

        let (_, diags3, _) = check(
            r#"
fn bad() {
    let mut v = Array.new[Int](2, 0)
    v[0] = { v[1] = 9; 42 }
}
"#,
        );
        assert!(diags3.items().iter().any(|d| d.code == "E_MUT_ALIAS"));

        let (_, diags4, db4) = check(
            r#"
fn copy_len(mut a: Array[u8], b: Array[u8]) -> usize {
    a[0] = b[0]
    b.len()
}
fn ok() {
    let mut b = Array.new[u8](2, 1)
    let _ = copy_len(mut b, b)
}
"#,
        );
        assert!(!diags4.has_errors(), "{}", diags4.render_all(&db4));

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

    #[test]
    fn sprint3_rows_lacks_optional_fields_and_monomorphization() {
        let (hir, diags, db) = check(
            r#"
type ServerConfig = {
    host: Str,
    port?: Int,
    tls_cert?: Str,
}

fn endpoint(cfg: { host: Str, port?: Int, ..r }) -> Str {
    let p = cfg.port ?? 8080
    cfg.host + ":" + p.to_str()
}

fn add_tag[r \ {tag}](x: { ..r }) -> { tag: Str, ..r } {
    { ..x, tag: "v1" }
}

fn main() -> Int {
    let dev = ServerConfig { host: "127.0.0.1" }
    let prod = ServerConfig { host: "0.0.0.0", port: 443, tls_cert: "/cert" }
    let _ = endpoint(dev)
    let _ = endpoint(prod)
    let _ = endpoint({ host: "localhost", port: 9000, debug: true })
    let _ = endpoint({ host: "minimal", debug: true })
    let tagged = add_tag({ name: "Ada" })
    let _ = tagged.tag
    0
}
"#,
        );
        assert!(!diags.has_errors(), "{}", diags.render_all(&db));
        // `endpoint` specialized across 3 distinct concrete shapes (ServerConfig, {debug,host,port}, {debug,host})
        let ep_count = hir
            .functions
            .iter()
            .filter(|f| f.name.starts_with("endpoint"))
            .count();
        assert_eq!(ep_count, 3, "expected 3 concrete specializations of `endpoint`");

        // Violating `r \ {tag}` must fail with `E_ROW_LACKS`.
        let (_, diags_lacks, _) = check(
            r#"
fn add_tag[r \ {tag}](x: { ..r }) -> { tag: Str, ..r } {
    { ..x, tag: "v1" }
}
fn bad() {
    let _ = add_tag({ tag: "already_here", name: "Ada" })
}
"#,
        );
        assert!(diags_lacks.items().iter().any(|d| d.code == "E_ROW_LACKS"));

        // Redundant `port?: Int?` must fail with `E_REDUNDANT_OPTIONAL_NULLABLE`.
        let (_, diags_red, _) = check(
            r#"
type Bad = { port?: Int? }
"#,
        );
        assert!(diags_red
            .items()
            .iter()
            .any(|d| d.code == "E_REDUNDANT_OPTIONAL_NULLABLE"));

        // Conflicting optional field type (`port: "bad"` vs `port?: Int`) must fail!
        let (_, diags_conflict, _) = check(
            r#"
fn endpoint(cfg: { host: Str, port?: Int, ..r }) -> Str { cfg.host }
fn bad() {
    let _ = endpoint({ host: "localhost", port: "bad" })
}
"#,
        );
        assert!(diags_conflict.has_errors());
    }

    #[test]
    fn sprint3_smart_casts_and_mut_invalidation() {
        let (_, diags_ok, db) = check(
            r#"
fn check_ok(s: Str?) -> usize {
    if s == null {
        return 0
    }
    s.len()
}
fn check_and(s: Str?) -> Bool {
    s != null and s.len() > 0
}
"#,
        );
        assert!(!diags_ok.has_errors(), "{}", diags_ok.render_all(&db));

        // Writing `null` invalidates active smart-cast!
        let (_, diags_bad, _) = check(
            r#"
fn bad(mut s: Str?) -> usize {
    if s != null {
        s = null
        return s.len()
    }
    0
}
"#,
        );
        assert!(diags_bad.has_errors());
    }

    #[test]
    fn sprint3_opaque_encapsulation_and_open_variant_narrowing() {
        // Cross-module opaque type encapsulation
        let (_, diags_ok, db_ok) = check_two_modules(
            (
                "main",
                r#"
use bank::{Account, new_account, get_balance}
fn main() -> Int {
    let a = new_account(1)
    let _ = to_str(a)
    get_balance(a)
}
"#,
            ),
            (
                "bank",
                r#"
pub opaque type Account = { id: u64, balance: Int }
pub fn new_account(id: u64) -> Account { Account { id: id, balance: 100 } }
pub fn get_balance(a: Account) -> Int { a.balance }
"#,
            ),
        );
        assert!(!diags_ok.has_errors(), "{}", diags_ok.render_all(&db_ok));

        // External field read, construction, row pass, `==`, `hash` must ALL fail!
        let (_, diags_bad, _) = check_two_modules(
            (
                "main",
                r#"
use bank::{Account, new_account}
fn read_id(x: { id: u64, ..r }) -> u64 { x.id }
fn main() -> Int {
    let a = new_account(1)
    let _ = a.balance
    let _ = Account { id: 2, balance: 0 }
    let _ = read_id(a)
    let _ = a == a
    let _ = hash(a)
    0
}
"#,
            ),
            (
                "bank",
                r#"
pub opaque type Account = { id: u64, balance: Int }
pub fn new_account(id: u64) -> Account { Account { id: id, balance: 100 } }
"#,
            ),
        );
        let codes: Vec<&str> = diags_bad.items().iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"E_OPAQUE_ACCESS"), "codes: {codes:?}");
        assert!(codes.contains(&"E_OPAQUE_EQUALITY"), "codes: {codes:?}");
        assert!(codes.contains(&"E_OPAQUE_HASH"), "codes: {codes:?}");

        // Open-variant row narrowing: `#Empty` statically eliminated!
        let (_, diags_narrow, db_n) = check(
            r#"
fn parse_port(raw: Str) {
    if raw == "" {
        #Empty
    } else {
        match Int.parse(raw) {
            #Ok(n) => #Ok(n)
            #InvalidInt(s) => #InvalidInt(s)
        }
    }
}
fn default_on_empty(res) {
    match res {
        #Empty => #Ok(8080)
        other => other
    }
}
fn main() -> Int {
    let r = default_on_empty(parse_port(""))
    // Exhaustive WITHOUT `#Empty`!
    match r {
        #Ok(p) => p
        #InvalidInt(_) => -1
    }
}
"#,
        );
        assert!(
            !diags_narrow.has_errors(),
            "{}",
            diags_narrow.render_all(&db_n)
        );
    }
}
