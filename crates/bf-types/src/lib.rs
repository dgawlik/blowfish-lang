//! Stage 2 & Stage 3: Hindley-Milner Type & Effect Inference, Static Row Polymorphism,
//! Nominal/Opaque/Alias Types, Flow-Sensitive Smart-Casts, Pattern Exhaustiveness,
//! and Stage 3 Monomorphization (`LANGUAGE.md §3, §5, §8.1–§8.2`).

pub mod aliasing;
mod builtins;
mod mono;
mod patterns;
mod smart_cast;
pub mod widening;

use bf_diagnostics::{DiagnosticBag, Span};
use bf_hir::*;
use bf_syntax::ast::{self, BinaryOp, UnaryOp};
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

#[derive(Debug, Clone)]
pub(crate) enum ConstValue {
    Int(i128),
    Uint(u128),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(String),
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct ConstEntry {
    module_id: ModuleId,
    is_pub: bool,
    ty: Ty,
    value: ConstValue,
    span: Span,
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
    Vec(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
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
    Array(Box<Ty>, usize),
    /// Nominal `type` or `opaque type` applied to generic arguments (`User`, `TreeNode[Int]`).
    Nominal {
        def_id: NominalDefId,
        args: Vec<Ty>,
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
    pub(crate) fn bytes() -> Self {
        Ty::Concrete(HirType::Bytes)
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

/// Union-find / substitution table for HM type variables, record row variables, and variant row variables.
#[derive(Default)]
pub(crate) struct TypeSubst {
    next_var: u32,
    pub bindings: HashMap<u32, Ty>,
    pub record_rows: HashMap<u32, RecordRowState>,
    pub variant_rows: HashMap<u32, VariantRowState>,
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
            Ty::Vec(inner) => Ty::Vec(Box::new(self.resolve_depth(inner, depth + 1))),
            Ty::Map(k, v) => Ty::Map(
                Box::new(self.resolve_depth(k, depth + 1)),
                Box::new(self.resolve_depth(v, depth + 1)),
            ),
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
            Ty::Array(elem, len) => Ty::Array(Box::new(self.resolve_depth(elem, depth + 1)), *len),
            Ty::Nominal { def_id, args } => Ty::Nominal {
                def_id: *def_id,
                args: args
                    .iter()
                    .map(|a| self.resolve_depth(a, depth + 1))
                    .collect(),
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
            Ty::Vec(inner)
            | Ty::RawVal(inner)
            | Ty::Nullable(inner)
            | Ty::CheckedOverflow(inner)
            | Ty::Array(inner, _) => self.occurs(id, &inner),
            Ty::Map(k, v) => self.occurs(id, &k) || self.occurs(id, &v),
            Ty::Range(_, Some(e)) => self.occurs(id, &e),
            Ty::Tuple(elems) => elems.iter().any(|e| self.occurs(id, e)),
            Ty::Nominal { args, .. } => args.iter().any(|a| self.occurs(id, a)),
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
            (Ty::Nullable(ia), Ty::Concrete(HirType::Nullable(ib)))
            | (Ty::Concrete(HirType::Nullable(ib)), Ty::Nullable(ia)) => {
                Ok(Ty::nullable(self.unify_exact(&ia, &Ty::Concrete(*ib))?))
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
            (Ty::Tuple(ea), Ty::Tuple(eb)) if ea.len() == eb.len() => {
                let mut res = Vec::with_capacity(ea.len());
                for (x, y) in ea.iter().zip(eb.iter()) {
                    res.push(self.unify_exact(x, y)?);
                }
                Ok(Ty::Tuple(res))
            }
            (Ty::Array(ea, la), Ty::Array(eb, lb)) if la == lb => {
                Ok(Ty::Array(Box::new(self.unify_exact(&ea, &eb)?), la))
            }
            (
                Ty::Nominal {
                    def_id: da,
                    args: aa,
                },
                Ty::Nominal {
                    def_id: db,
                    args: ab,
                },
            ) if da == db && aa.len() == ab.len() => {
                let mut res = Vec::with_capacity(aa.len());
                for (x, y) in aa.iter().zip(ab.iter()) {
                    res.push(self.unify_exact(x, y)?);
                }
                Ok(Ty::Nominal {
                    def_id: da,
                    args: res,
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
            Ty::Vec(inner) => format!("Vec[{}]", self.format_ty_with_defs(&inner, defs)),
            Ty::Map(k, v) => format!(
                "Map[{}, {}]",
                self.format_ty_with_defs(&k, defs),
                self.format_ty_with_defs(&v, defs)
            ),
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
            Ty::Nominal { def_id, args } => {
                let name = defs
                    .get(def_id.0 as usize)
                    .map(|d| d.name.as_str())
                    .unwrap_or("Nominal");
                if args.is_empty() {
                    name.to_string()
                } else {
                    let as_s: Vec<String> = args
                        .iter()
                        .map(|a| self.format_ty_with_defs(a, defs))
                        .collect();
                    format!("{name}[{}]", as_s.join(", "))
                }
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
    Field { name: String, span: Span },
    TupleIndex { index: usize, span: Span },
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
#[derive(Debug, Clone)]
pub(crate) struct CallInst {
    pub type_vars: Vec<(u32, Ty)>,
    pub record_rows: Vec<(u32, u32)>,
    pub variant_rows: Vec<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub(crate) struct TypedExpr {
    pub kind: TypedExprKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub(crate) enum TypedExprKind {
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
    /// `(row_var_id, lacks_fields)`
    pub record_rows: Vec<(u32, BTreeSet<String>)>,
    /// `(vrow_id, optional (parent_vrow_id, excluded_tags))`
    pub variant_rows: Vec<(u32, Option<(u32, BTreeSet<String>)>)>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct FnSig {
    pub id: FnId,
    pub module_id: ModuleId,
    pub name: String,
    pub is_pub: bool,
    pub is_effectful: bool,
    pub effect_ceiling: Option<EffectSet>,
    pub explicit_type_param_vars: Vec<u32>,
    pub params: Vec<(LocalId, String, bool, Ty)>,
    pub ret_ty: Ty,
    pub is_polymorphic: bool,
    pub scheme: FnScheme,
    pub span: Span,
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

/// Active type/row parameter scope while resolving a `type`, `alias`, or `fn` signature.
#[derive(Default, Clone)]
struct TypeParamScope {
    type_vars: HashMap<String, u32>,
    record_rows: HashMap<String, u32>,
    variant_rows: HashMap<String, u32>,
}

pub(crate) struct TypeChecker<'a> {
    pub subst: TypeSubst,
    pub diags: &'a mut DiagnosticBag,
    pub module_names: Vec<String>,
    pub cur_module_id: ModuleId,

    // Per-module symbol tables
    mod_by_name: HashMap<String, ModuleId>,
    /// Per-module `use` namespaces (`short_name -> full_path`).
    imported_modules: Vec<HashMap<String, Vec<String>>>,
    /// Per-module imported items (`local_name -> (source_module_id, orig_name)`).
    imported_items: Vec<HashMap<String, (ModuleId, String)>>,

    pub nominal_defs: Vec<NominalDef>,
    nominal_by_mod_name: HashMap<(ModuleId, String), NominalDefId>,
    aliases_by_mod_name: HashMap<(ModuleId, String), AliasEntry>,
    alias_expanding: Vec<(ModuleId, String)>,
    consts_by_mod_name: HashMap<(ModuleId, String), ConstEntry>,

    pub fn_sigs: Vec<FnSig>,
    fn_by_mod_name: HashMap<(ModuleId, String), FnId>,

    /// Variant row vars explicitly written in annotations (`[ #A | ..r ]`), which must stay open.
    pub explicit_open_variant_rows: HashSet<u32>,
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

    let mut checker = TypeChecker {
        subst: TypeSubst::default(),
        diags,
        module_names,
        cur_module_id: ModuleId(0),
        mod_by_name,
        imported_modules,
        imported_items: vec![HashMap::new(); mod_count],
        nominal_defs: Vec::new(),
        nominal_by_mod_name: HashMap::new(),
        aliases_by_mod_name: HashMap::new(),
        alias_expanding: Vec::new(),
        consts_by_mod_name: HashMap::new(),
        fn_sigs: Vec::new(),
        fn_by_mod_name: HashMap::new(),
        explicit_open_variant_rows: HashSet::new(),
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
        smart_casts: SmartCastState::default(),
        suppress_smart_cast: false,
        type_param_scope: TypeParamScope::default(),
        shadow_candidates: Vec::new(),
        outer_mut_used_after_shadow: HashSet::new(),
    };
    checker.run_modules(modules)
}

impl<'a> TypeChecker<'a> {
    fn run_modules(&mut self, modules: &[ModuleInput<'_>]) -> HirProgram {
        // =====================================================================
        // Pass 0: Collect `use`, `alias`, nominal `type` placeholders, and `const` ASTs
        // =====================================================================
        let mut type_asts: Vec<(NominalDefId, ModuleId, &ast::TypeDecl)> = Vec::new();
        let mut const_asts: Vec<(ModuleId, &ast::ConstDecl)> = Vec::new();
        let mut fn_asts: Vec<(ModuleId, &ast::FnDecl)> = Vec::new();

        for (m_idx, m_in) in modules.iter().enumerate() {
            let mod_id = ModuleId(m_idx as u32);
            self.cur_module_id = mod_id;

            for item in &m_in.program.items {
                match item {
                    ast::Item::Use(u) => {
                        let parts: Vec<String> = u.path.iter().map(|s| s.node.clone()).collect();
                        if u.group.is_empty() {
                            let alias = u
                                .alias
                                .as_ref()
                                .map(|a| a.node.clone())
                                .unwrap_or_else(|| parts.last().cloned().unwrap_or_default());
                            self.imported_modules[m_idx].insert(alias.clone(), parts.clone());
                            // If `use other_mod::Item`, also register direct item import.
                            if parts.len() >= 2 {
                                let mod_key = parts[..parts.len() - 1].join("::");
                                if let Some(&src_mod) = self.mod_by_name.get(&mod_key) {
                                    self.imported_items[m_idx]
                                        .insert(alias, (src_mod, parts.last().unwrap().clone()));
                                }
                            }
                        } else {
                            let mod_key = parts.join("::");
                            let src_mod_opt = self.mod_by_name.get(&mod_key).copied();
                            for it in &u.group {
                                let mut full = parts.clone();
                                full.push(it.name.node.clone());
                                let alias = it
                                    .alias
                                    .as_ref()
                                    .map(|a| a.node.clone())
                                    .unwrap_or_else(|| it.name.node.clone());
                                self.imported_modules[m_idx].insert(alias.clone(), full);
                                if let Some(src_mod) = src_mod_opt {
                                    self.imported_items[m_idx]
                                        .insert(alias, (src_mod, it.name.node.clone()));
                                }
                            }
                        }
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
                        for tp in &td.type_params {
                            if let ast::TypeParam::Type { name, .. } = tp {
                                type_params.push(name.node.clone());
                                type_param_vars.push(self.subst.fresh_var_id());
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
                            body: NominalBodyKind::Newtype(Ty::unit()),
                            span: td.span,
                        });
                        self.nominal_by_mod_name.insert(key, def_id);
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
                    }
                    ast::Item::Const(cd) => {
                        const_asts.push((mod_id, cd));
                    }
                    ast::Item::Fn(f) => {
                        let key = (mod_id, f.name.node.clone());
                        if self.fn_by_mod_name.contains_key(&key) {
                            self.diags.error(
                                "E_DUPLICATE_FN",
                                format!("duplicate function definition `{}`", f.name.node),
                                f.name.span,
                            );
                            continue;
                        }
                        let id = FnId(self.fn_sigs.len() as u32);
                        self.fn_by_mod_name.insert(key, id);
                        self.fn_sigs.push(FnSig {
                            id,
                            module_id: mod_id,
                            name: f.name.node.clone(),
                            is_pub: f.is_pub,
                            is_effectful: f.effect.is_some(),
                            effect_ceiling: None,
                            explicit_type_param_vars: Vec::new(),
                            params: Vec::new(),
                            ret_ty: Ty::unit(),
                            is_polymorphic: false,
                            scheme: FnScheme::default(),
                            span: f.span,
                        });
                        self.direct_effects.push(EffectSet::new());
                        self.call_graph.push(Vec::new());
                        fn_asts.push((mod_id, f));
                    }
                }
            }
        }

        // =====================================================================
        // Pass 1: Resolve nominal `type` bodies, validate aliases, evaluate `const`s,
        //         and resolve `fn` signatures
        // =====================================================================
        // Validate every alias expands without cycles (even if unused!).
        let alias_keys: Vec<(ModuleId, String)> = self.aliases_by_mod_name.keys().cloned().collect();
        for (mod_id, aname) in alias_keys {
            self.cur_module_id = mod_id;
            let entry = self.aliases_by_mod_name[&(mod_id, aname.clone())].clone();
            let dummy_args: Vec<Ty> = entry
                .decl
                .type_params
                .iter()
                .map(|_| self.subst.fresh_var())
                .collect();
            let _ = self.expand_alias(mod_id, &aname, &dummy_args, entry.decl.span);
        }

        for (def_id, mod_id, td) in type_asts {
            self.cur_module_id = mod_id;
            let mut tp_scope = TypeParamScope::default();
            {
                let def = &self.nominal_defs[def_id.0 as usize];
                for (name, &vid) in def.type_params.iter().zip(def.type_param_vars.iter()) {
                    tp_scope.type_vars.insert(name.clone(), vid);
                }
            }
            self.type_param_scope = tp_scope;
            let body = self.resolve_nominal_body(&td.body);
            self.type_param_scope = TypeParamScope::default();
            self.nominal_defs[def_id.0 as usize].body = body;
        }

        for (mod_id, cd) in const_asts {
            self.cur_module_id = mod_id;
            let ty = self.resolve_type_expr(&cd.ty);
            if let Some(val) = self.eval_const_expr(&cd.value, &ty) {
                self.consts_by_mod_name.insert(
                    (mod_id, cd.name.node.clone()),
                    ConstEntry {
                        module_id: mod_id,
                        is_pub: cd.is_pub,
                        ty,
                        value: val,
                        span: cd.span,
                    },
                );
            }
        }

        // Resolve function signatures (binding explicit type/row params + lacks constraints).
        for (idx, (mod_id, f)) in fn_asts.iter().enumerate() {
            self.cur_module_id = *mod_id;
            let mut tp_scope = TypeParamScope::default();
            let mut explicit_vars = Vec::new();
            for tp in &f.type_params {
                match tp {
                    ast::TypeParam::Type { name, .. } => {
                        let vid = self.subst.fresh_var_id();
                        tp_scope.type_vars.insert(name.node.clone(), vid);
                        explicit_vars.push(vid);
                    }
                    ast::TypeParam::Row { name, lacks, .. } => {
                        let lack_set: BTreeSet<String> =
                            lacks.iter().map(|s| s.node.clone()).collect();
                        let rid = self.subst.fresh_record_row(lack_set);
                        tp_scope.record_rows.insert(name.node.clone(), rid);
                    }
                    ast::TypeParam::Const { name, .. } => {
                        let vid = self.subst.fresh_var_id();
                        tp_scope.type_vars.insert(name.node.clone(), vid);
                        explicit_vars.push(vid);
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
            self.type_param_scope = TypeParamScope::default();

            let sig = &mut self.fn_sigs[idx];
            sig.effect_ceiling = effect_ceiling;
            sig.explicit_type_param_vars = explicit_vars;
            sig.params = params;
            sig.ret_ty = ret_ty;
        }

        // =====================================================================
        // Pass 2: Typecheck function bodies in callee-first SCC topological order
        //         and generalize polymorphic / row-polymorphic functions into `FnScheme`s
        // =====================================================================
        let sccs = self.compute_call_sccs(&fn_asts);
        let mut typed_bodies: Vec<Option<TypedBlock>> = vec![None; fn_asts.len()];

        for scc in sccs {
            // Check every function in this SCC
            for &idx in &scc {
                let (mod_id, f_ast) = fn_asts[idx];
                self.cur_module_id = mod_id;
                self.cur_fn_idx = idx;
                self.cur_ret_ty = self.fn_sigs[idx].ret_ty.clone();
                self.next_local_id = self.fn_sigs[idx].params.len() as u32;
                self.scopes.clear();
                self.loops.clear();
                self.smart_casts = SmartCastState::default();
                self.shadow_candidates.clear();
                self.outer_mut_used_after_shadow.clear();

                // Populate type param scope for explicit generic annotations inside body
                let mut body_tp = TypeParamScope::default();
                for (tp, &vid) in f_ast
                    .type_params
                    .iter()
                    .filter_map(|t| match t {
                        ast::TypeParam::Type { name, .. } => Some(name.node.clone()),
                        _ => None,
                    })
                    .zip(self.fn_sigs[idx].explicit_type_param_vars.iter())
                {
                    body_tp.type_vars.insert(tp, vid);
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
                self.type_param_scope = TypeParamScope::default();
                self.emit_shadow_warnings();
                typed_bodies[idx] = Some(body);
            }

            // Generalize each function in this SCC if it has explicit type params or free
            // type/record-row/variant-row variables in its parameter types!
            for &idx in &scc {
                self.generalize_fn_if_polymorphic(idx, fn_asts[idx].1);
            }
        }

        // Tag typo safety warning (`LANGUAGE.md §3.3`): warn if a private helper constructs
        // a tag that is never matched anywhere in the compilation unit.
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
            if !self.matched_tags.contains(tag)
                && !nominal_adt_tags.contains(tag)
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
        let final_bodies: Vec<TypedBlock> = typed_bodies
            .into_iter()
            .map(|b| b.expect("every function body must be checked"))
            .collect();
        let raw_thunks = std::mem::take(&mut self.expect_exit_thunks);
        let program = mono::Monomorphizer::run(self, final_bodies, inferred_effects, raw_thunks);

        // Pass 5: Disjoint-place & sibling-mutation aliasing checks.
        aliasing::check_program_aliasing(&program, self.diags);
        program
    }

    /// Computes Tarjan's SCCs over static AST function calls in callee-first topological order.
    fn compute_call_sccs(&self, fn_asts: &[(ModuleId, &ast::FnDecl)]) -> Vec<Vec<usize>> {
        let n = fn_asts.len();
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (idx, (mod_id, f)) in fn_asts.iter().enumerate() {
            let mut called_names = HashSet::new();
            collect_called_ident_names_in_block(&f.body, &mut called_names);
            for cname in called_names {
                if let Some(target_id) = self.lookup_fn_id_in_module(*mod_id, &cname) {
                    edges[idx].push(target_id.0 as usize);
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
        let mut param_rrows = BTreeSet::new();
        let mut param_vrows = BTreeSet::new();

        let param_tys: Vec<Ty> = self.fn_sigs[idx]
            .params
            .iter()
            .map(|(_, _, _, t)| t.clone())
            .collect();
        for pt in &param_tys {
            self.collect_free_vars(pt, &mut param_tvars, &mut param_rrows, &mut param_vrows);
        }

        let has_explicit = !f_ast.type_params.is_empty();
        if !has_explicit && param_tvars.is_empty() && param_rrows.is_empty() && param_vrows.is_empty()
        {
            return;
        }

        // Collect all free vars across both params and ret_ty!
        let ret_ty = self.fn_sigs[idx].ret_ty.clone();
        let mut all_tvars = param_tvars;
        let mut all_rrows = param_rrows;
        let mut all_vrows = param_vrows;
        for &v in &self.fn_sigs[idx].explicit_type_param_vars {
            if let Ty::Var(root_v) = self.subst.resolve(&Ty::Var(v)) {
                all_tvars.insert(root_v);
            }
        }
        self.collect_free_vars(&ret_ty, &mut all_tvars, &mut all_rrows, &mut all_vrows);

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
            record_rows,
            variant_rows,
        };
    }

    fn collect_free_vars(
        &self,
        ty: &Ty,
        tvars: &mut BTreeSet<u32>,
        rrows: &mut BTreeSet<u32>,
        vrows: &mut BTreeSet<u32>,
    ) {
        match self.subst.resolve(ty) {
            Ty::Var(id) => {
                tvars.insert(id);
            }
            Ty::Vec(i)
            | Ty::RawVal(i)
            | Ty::Nullable(i)
            | Ty::CheckedOverflow(i)
            | Ty::Array(i, _) => self.collect_free_vars(&i, tvars, rrows, vrows),
            Ty::Map(k, v) => {
                self.collect_free_vars(&k, tvars, rrows, vrows);
                self.collect_free_vars(&v, tvars, rrows, vrows);
            }
            Ty::Range(_, Some(e)) => self.collect_free_vars(&e, tvars, rrows, vrows),
            Ty::Tuple(es) => {
                for e in es {
                    self.collect_free_vars(&e, tvars, rrows, vrows);
                }
            }
            Ty::Nominal { args, .. } => {
                for a in args {
                    self.collect_free_vars(&a, tvars, rrows, vrows);
                }
            }
            Ty::Record { fields, tail } => {
                for rf in fields.values() {
                    self.collect_free_vars(&rf.ty, tvars, rrows, vrows);
                }
                if let Some(r) = tail {
                    rrows.insert(self.subst.find_record_row(r));
                }
            }
            Ty::Variant { arms, open_var } => {
                for ps in arms.values() {
                    for p in ps {
                        self.collect_free_vars(p, tvars, rrows, vrows);
                    }
                }
                if let Some(v) = open_var {
                    vrows.insert(self.subst.find_variant_row(v));
                }
            }
            _ => {}
        }
    }

    fn instantiate_fn_scheme(
        &mut self,
        callee_idx: usize,
        explicit_type_args: &[ast::TypeExpr],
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
        // Apply any explicit call-site type arguments (`id[Int](42)`, `swap[Int, Str](p)`).
        if !explicit_type_args.is_empty() {
            if explicit_type_args.len() != sig.explicit_type_param_vars.len() {
                self.diags.error(
                    "E_TYPE_ARITY",
                    format!(
                        "function `{}` expects {} type argument(s), found {}",
                        sig.name,
                        sig.explicit_type_param_vars.len(),
                        explicit_type_args.len()
                    ),
                    span,
                );
            } else {
                for (&v, te) in sig
                    .explicit_type_param_vars
                    .iter()
                    .zip(explicit_type_args.iter())
                {
                    let resolved = self.resolve_type_expr(te);
                    let root_v = match self.subst.resolve(&Ty::Var(v)) {
                        Ty::Var(rv) => rv,
                        _ => v,
                    };
                    tv_map.insert(root_v, resolved);
                }
            }
        }

        let mut rr_map: HashMap<u32, u32> = HashMap::new();
        for (r, lacks) in &sig.scheme.record_rows {
            let fresh_r = self.subst.fresh_record_row(lacks.clone());
            rr_map.insert(*r, fresh_r);
        }

        let mut vr_map: HashMap<u32, u32> = HashMap::new();
        // First allocate fresh open variant rows for all non-narrowed scheme variant rows.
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
                                .map(|p| self.apply_scheme_subst(&p, &tv_map, &rr_map, &vr_map))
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
        // Then allocate narrowed variant rows preserving their parent narrowing link!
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
                (*is_mut, self.apply_scheme_subst(ty, &tv_map, &rr_map, &vr_map))
            })
            .collect();
        let inst_ret = self.apply_scheme_subst(&sig.ret_ty, &tv_map, &rr_map, &vr_map);

        let call_inst = CallInst {
            type_vars: sig
                .scheme
                .type_vars
                .iter()
                .map(|v| (*v, tv_map[v].clone()))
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
        };

        (inst_params, inst_ret, Some(call_inst))
    }

    fn apply_scheme_subst(
        &self,
        ty: &Ty,
        tv_map: &HashMap<u32, Ty>,
        rr_map: &HashMap<u32, u32>,
        vr_map: &HashMap<u32, u32>,
    ) -> Ty {
        match self.subst.resolve(ty) {
            Ty::Var(id) => tv_map.get(&id).cloned().unwrap_or(Ty::Var(id)),
            Ty::Vec(i) => Ty::Vec(Box::new(
                self.apply_scheme_subst(&i, tv_map, rr_map, vr_map),
            )),
            Ty::Map(k, v) => Ty::Map(
                Box::new(self.apply_scheme_subst(&k, tv_map, rr_map, vr_map)),
                Box::new(self.apply_scheme_subst(&v, tv_map, rr_map, vr_map)),
            ),
            Ty::RawVal(i) => Ty::RawVal(Box::new(
                self.apply_scheme_subst(&i, tv_map, rr_map, vr_map),
            )),
            Ty::Nullable(i) => Ty::nullable(self.apply_scheme_subst(&i, tv_map, rr_map, vr_map)),
            Ty::Range(k, e) => Ty::Range(
                k,
                e.map(|x| Box::new(self.apply_scheme_subst(&x, tv_map, rr_map, vr_map))),
            ),
            Ty::CheckedOverflow(i) => Ty::CheckedOverflow(Box::new(
                self.apply_scheme_subst(&i, tv_map, rr_map, vr_map),
            )),
            Ty::Tuple(es) => Ty::Tuple(
                es.iter()
                    .map(|e| self.apply_scheme_subst(e, tv_map, rr_map, vr_map))
                    .collect(),
            ),
            Ty::Array(e, n) => Ty::Array(
                Box::new(self.apply_scheme_subst(&e, tv_map, rr_map, vr_map)),
                n,
            ),
            Ty::Nominal { def_id, args } => Ty::Nominal {
                def_id,
                args: args
                    .iter()
                    .map(|a| self.apply_scheme_subst(a, tv_map, rr_map, vr_map))
                    .collect(),
            },
            Ty::Record { fields, tail } => Ty::Record {
                fields: fields
                    .into_iter()
                    .map(|(k, rf)| {
                        (
                            k,
                            RecordFieldTy {
                                ty: self.apply_scheme_subst(&rf.ty, tv_map, rr_map, vr_map),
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
                                .map(|p| self.apply_scheme_subst(&p, tv_map, rr_map, vr_map))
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
            // Also catch transparent alias to `T?` written directly on an optional field (unless via generic param)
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

    fn eval_const_expr(&mut self, expr: &ast::Expr, expected: &Ty) -> Option<ConstValue> {
        let res_ty = self.subst.resolve(expected);
        match &expr.kind {
            ast::ExprKind::IntLit(v) => match res_ty {
                Ty::Concrete(HirType::Int(k)) if !k.is_signed() => Some(ConstValue::Uint(*v)),
                Ty::Concrete(HirType::Int(_)) => Some(ConstValue::Int(*v as i128)),
                _ => {
                    self.diags.error(
                        "E_TYPE_MISMATCH",
                        format!("integer literal does not match const type `{}`", self.subst.format_ty(&res_ty)),
                        expr.span,
                    );
                    None
                }
            },
            ast::ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => match &inner.kind {
                ast::ExprKind::IntLit(v) => Some(ConstValue::Int(-(*v as i128))),
                ast::ExprKind::FloatLit(v) => Some(ConstValue::Float(-*v)),
                _ => {
                    self.diags.error("E_CONST_EVAL", "unsupported const unary expression", expr.span);
                    None
                }
            },
            ast::ExprKind::FloatLit(v) => Some(ConstValue::Float(*v)),
            ast::ExprKind::BoolLit(b) => Some(ConstValue::Bool(*b)),
            ast::ExprKind::CharLit(c) => Some(ConstValue::Char(*c)),
            ast::ExprKind::StrLit(s) => Some(ConstValue::Str(s.clone())),
            _ => {
                self.diags.error(
                    "E_CONST_EVAL",
                    "const initializer must be a scalar or string literal in Sprint 3",
                    expr.span,
                );
                None
            }
        }
    }

    pub(crate) fn resolve_const_path(&mut self, path: &[String], span: Span) -> Option<(Ty, ConstValue)> {
        if path.len() == 1 {
            let name = &path[0];
            if let Some(entry) = self.consts_by_mod_name.get(&(self.cur_module_id, name.clone())) {
                return Some((entry.ty.clone(), entry.value.clone()));
            }
            if let Some((src_mod, orig)) = self.imported_items[self.cur_module_id.0 as usize]
                .get(name)
                .cloned()
            {
                if let Some(entry) = self.consts_by_mod_name.get(&(src_mod, orig.clone())).cloned() {
                    if !entry.is_pub && src_mod != self.cur_module_id {
                        self.diags.error(
                            "E_PRIVATE_ITEM",
                            format!("const `{orig}` is private to module `{}`", self.module_names[src_mod.0 as usize]),
                            span,
                        );
                    }
                    return Some((entry.ty, entry.value));
                }
            }
            None
        } else {
            let mod_key = path[..path.len() - 1].join("::");
            let item = path.last().unwrap();
            let src_mod = self.resolve_module_prefix(&mod_key)?;
            let entry = self.consts_by_mod_name.get(&(src_mod, item.clone())).cloned()?;
            if !entry.is_pub && src_mod != self.cur_module_id {
                self.diags.error(
                    "E_PRIVATE_ITEM",
                    format!("const `{item}` is private to module `{}`", self.module_names[src_mod.0 as usize]),
                    span,
                );
            }
            Some((entry.ty, entry.value))
        }
    }

    fn resolve_module_prefix(&self, mod_key: &str) -> Option<ModuleId> {
        if let Some(&id) = self.mod_by_name.get(mod_key) {
            return Some(id);
        }
        if let Some(full) = self.imported_modules[self.cur_module_id.0 as usize].get(mod_key) {
            let joined = full.join("::");
            if let Some(&id) = self.mod_by_name.get(&joined) {
                return Some(id);
            }
        }
        None
    }

    pub(crate) fn lookup_nominal_path(&mut self, path: &[String], span: Span) -> Option<NominalDefId> {
        if path.len() == 1 {
            let name = &path[0];
            if let Some(&id) = self.nominal_by_mod_name.get(&(self.cur_module_id, name.clone())) {
                return Some(id);
            }
            if let Some((src_mod, orig)) = self.imported_items[self.cur_module_id.0 as usize]
                .get(name)
                .cloned()
            {
                if let Some(&id) = self.nominal_by_mod_name.get(&(src_mod, orig.clone())) {
                    if !self.nominal_defs[id.0 as usize].is_pub && src_mod != self.cur_module_id {
                        self.diags.error(
                            "E_PRIVATE_ITEM",
                            format!(
                                "type `{orig}` is private to module `{}`",
                                self.module_names[src_mod.0 as usize]
                            ),
                            span,
                        );
                    }
                    return Some(id);
                }
            }
            None
        } else {
            let mod_key = path[..path.len() - 1].join("::");
            let item = path.last().unwrap();
            let src_mod = self.resolve_module_prefix(&mod_key)?;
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
            if let Some((src_mod, orig)) = self.imported_items[self.cur_module_id.0 as usize]
                .get(name)
                .cloned()
            {
                if let Some(entry) = self.aliases_by_mod_name.get(&(src_mod, orig.clone())) {
                    if !entry.is_pub && src_mod != self.cur_module_id {
                        self.diags.error(
                            "E_PRIVATE_ITEM",
                            format!(
                                "alias `{orig}` is private to module `{}`",
                                self.module_names[src_mod.0 as usize]
                            ),
                            span,
                        );
                    }
                    return Some((src_mod, orig));
                }
            }
            None
        } else {
            let mod_key = path[..path.len() - 1].join("::");
            let item = path.last().unwrap();
            let src_mod = self.resolve_module_prefix(&mod_key)?;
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
        let expected_params: Vec<String> = entry
            .decl
            .type_params
            .iter()
            .filter_map(|tp| match tp {
                ast::TypeParam::Type { name, .. } => Some(name.node.clone()),
                _ => None,
            })
            .collect();
        if args.len() != expected_params.len() {
            self.diags.error(
                "E_TYPE_ARITY",
                format!(
                    "alias `{name}` expects {} type argument(s), found {}",
                    expected_params.len(),
                    args.len()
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
        let mut sub_map = HashMap::new();
        for (pname, arg_ty) in expected_params.iter().zip(args.iter()) {
            let vid = self.subst.fresh_var_id();
            inner_tp.type_vars.insert(pname.clone(), vid);
            sub_map.insert(vid, arg_ty.clone());
        }
        self.type_param_scope = inner_tp;
        let body_ty = self.resolve_type_expr(&entry.decl.body);
        self.type_param_scope = saved_tp;
        self.cur_module_id = saved_mod;
        self.alias_expanding.pop();

        self.apply_scheme_subst(&body_ty, &sub_map, &HashMap::new(), &HashMap::new())
    }

    pub(crate) fn instantiate_nominal_body(
        &self,
        def_id: NominalDefId,
        args: &[Ty],
    ) -> NominalBodyKind {
        let def = &self.nominal_defs[def_id.0 as usize];
        let mut tv_map = HashMap::new();
        for (&vid, arg) in def.type_param_vars.iter().zip(args.iter()) {
            tv_map.insert(vid, arg.clone());
        }
        let empty_rr = HashMap::new();
        let empty_vr = HashMap::new();
        match &def.body {
            NominalBodyKind::Record(fields) => NominalBodyKind::Record(
                fields
                    .iter()
                    .map(|(n, rf)| {
                        let mut ft = self.apply_scheme_subst(&rf.ty, &tv_map, &empty_rr, &empty_vr);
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
                                .map(|p| self.apply_scheme_subst(p, &tv_map, &empty_rr, &empty_vr))
                                .collect(),
                        )
                    })
                    .collect(),
            ),
            NominalBodyKind::Newtype(inner) => {
                NominalBodyKind::Newtype(self.apply_scheme_subst(inner, &tv_map, &empty_rr, &empty_vr))
            }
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

    /// Rejects built-in structural `==`/`!=` or `hash` on a foreign `opaque type` (`LANGUAGE.md §3.1`).
    pub(crate) fn check_not_foreign_opaque_for_op(
        &mut self,
        ty: &Ty,
        span: Span,
        code: &str,
        op_desc: &str,
    ) {
        if let Some(def_id) = self.find_foreign_opaque(ty) {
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

    fn find_foreign_opaque(&self, ty: &Ty) -> Option<NominalDefId> {
        match self.subst.resolve(ty) {
            Ty::Nominal { def_id, args } => {
                let def = &self.nominal_defs[def_id.0 as usize];
                if def.is_opaque && def.module_id != self.cur_module_id {
                    return Some(def_id);
                }
                for a in args {
                    if let Some(f) = self.find_foreign_opaque(&a) {
                        return Some(f);
                    }
                }
                None
            }
            Ty::Vec(i)
            | Ty::RawVal(i)
            | Ty::Nullable(i)
            | Ty::CheckedOverflow(i)
            | Ty::Array(i, _) => self.find_foreign_opaque(&i),
            Ty::Map(k, v) => self
                .find_foreign_opaque(&k)
                .or_else(|| self.find_foreign_opaque(&v)),
            Ty::Range(_, Some(e)) => self.find_foreign_opaque(&e),
            Ty::Tuple(es) => es.iter().find_map(|e| self.find_foreign_opaque(e)),
            Ty::Record { fields, .. } => fields
                .values()
                .find_map(|rf| self.find_foreign_opaque(&rf.ty)),
            Ty::Variant { arms, .. } => arms
                .values()
                .flat_map(|ps| ps.iter())
                .find_map(|p| self.find_foreign_opaque(p)),
            _ => None,
        }
    }

    fn lookup_fn_id_in_module(&self, mod_id: ModuleId, name: &str) -> Option<FnId> {
        if let Some(&id) = self.fn_by_mod_name.get(&(mod_id, name.to_string())) {
            return Some(id);
        }
        if let Some((src_mod, orig)) = self.imported_items[mod_id.0 as usize].get(name) {
            return self.fn_by_mod_name.get(&(*src_mod, orig.clone())).copied();
        }
        None
    }

    fn lookup_fn_for_call(&mut self, name: &str, span: Span) -> Option<FnId> {
        if let Some(&id) = self
            .fn_by_mod_name
            .get(&(self.cur_module_id, name.to_string()))
        {
            return Some(id);
        }
        if let Some((src_mod, orig)) = self.imported_items[self.cur_module_id.0 as usize]
            .get(name)
            .cloned()
        {
            if let Some(&id) = self.fn_by_mod_name.get(&(src_mod, orig.clone())) {
                if !self.fn_sigs[id.0 as usize].is_pub && src_mod != self.cur_module_id {
                    self.diags.error(
                        "E_PRIVATE_ITEM",
                        format!(
                            "function `{orig}` is private to module `{}`",
                            self.module_names[src_mod.0 as usize]
                        ),
                        span,
                    );
                }
                return Some(id);
            }
        }
        None
    }

    fn lookup_module_fn(&mut self, mod_name: &str, fn_name: &str, span: Span) -> Option<FnId> {
        let src_mod = self.resolve_module_prefix(mod_name)?;
        let &id = self.fn_by_mod_name.get(&(src_mod, fn_name.to_string()))?;
        if !self.fn_sigs[id.0 as usize].is_pub && src_mod != self.cur_module_id {
            self.diags.error(
                "E_PRIVATE_ITEM",
                format!(
                    "function `{fn_name}` is private to module `{}`",
                    self.module_names[src_mod.0 as usize]
                ),
                span,
            );
        }
        Some(id)
    }

    // =========================================================================
    // Type Expression Resolution
    // =========================================================================

    pub(crate) fn resolve_type_expr(&mut self, te: &ast::TypeExpr) -> Ty {
        match &te.kind {
            ast::TypeExprKind::Unit => Ty::unit(),
            ast::TypeExprKind::Tuple(elems) => {
                Ty::Tuple(elems.iter().map(|e| self.resolve_type_expr(e)).collect())
            }
            ast::TypeExprKind::Array { elem, len } => {
                Ty::Array(Box::new(self.resolve_type_expr(elem)), *len)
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
                    // Row lacks constraint: `..r` automatically lacks all explicitly named fields in `{ f: T, ..r }`!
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
                // 1. Check active generic type parameter (`T`, `U`, ...)
                if path.len() == 1 && args.is_empty() {
                    if let Some(&vid) = self.type_param_scope.type_vars.get(&path[0]) {
                        return Ty::Var(vid);
                    }
                }
                // 2. Check transparent `alias`
                if let Some((amod, aname)) = self.lookup_alias_path(path, te.span) {
                    let resolved_args: Vec<Ty> =
                        args.iter().map(|a| self.resolve_type_expr(a)).collect();
                    return self.expand_alias(amod, &aname, &resolved_args, te.span);
                }
                // 3. Check nominal `type` / `opaque type`
                if let Some(def_id) = self.lookup_nominal_path(path, te.span) {
                    let expected_n = self.nominal_defs[def_id.0 as usize].type_params.len();
                    if args.len() != expected_n {
                        self.diags.error(
                            "E_TYPE_ARITY",
                            format!(
                                "type `{}` expects {} type argument(s), found {}",
                                self.nominal_defs[def_id.0 as usize].name,
                                expected_n,
                                args.len()
                            ),
                            te.span,
                        );
                        let fresh: Vec<Ty> =
                            (0..expected_n).map(|_| self.subst.fresh_var()).collect();
                        return Ty::Nominal {
                            def_id,
                            args: fresh,
                        };
                    }
                    let resolved_args: Vec<Ty> =
                        args.iter().map(|a| self.resolve_type_expr(a)).collect();
                    return Ty::Nominal {
                        def_id,
                        args: resolved_args,
                    };
                }

                // 4. Built-in generic & primitive types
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

    // =========================================================================
    // Scope & Local Helpers
    // =========================================================================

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
        let depth = self.scopes.len().saturating_sub(1);
        if depth > 0 {
            for scope in self.scopes[..depth].iter().rev() {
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

    pub(crate) fn alloc_local_binding(
        &mut self,
        name: String,
        is_mut: bool,
        ty: Ty,
        span: Span,
    ) -> LocalId {
        self.register_shadow_check(&name, span);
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

    pub(crate) fn lookup_local(&mut self, name: &str) -> Option<LocalBinding> {
        let cur_depth = self.scopes.len().saturating_sub(1);
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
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

    pub(crate) fn lookup_local_readonly(&self, name: &str) -> Option<&LocalBinding> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(b);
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
                // Const item path (`MAX_PORT`, `mod::MAX_PORT`)
                if let Some((cty, cval)) = self.resolve_const_path(path, expr.span) {
                    let kind = match cval {
                        ConstValue::Int(v) => TypedExprKind::IntLit {
                            neg: v < 0,
                            raw: v.unsigned_abs(),
                        },
                        ConstValue::Uint(v) => TypedExprKind::IntLit { neg: false, raw: v },
                        ConstValue::Float(v) => TypedExprKind::FloatLit(v),
                        ConstValue::Bool(b) => TypedExprKind::BoolLit(b),
                        ConstValue::Char(c) => TypedExprKind::CharLit(c),
                        ConstValue::Str(s) => TypedExprKind::StrLit(s),
                    };
                    return TypedExpr {
                        kind,
                        ty: cty,
                        span: expr.span,
                    };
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
                    ty: Ty::Array(Box::new(elem_ty), len),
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
                let elems = vec![te; *count];
                TypedExpr {
                    kind: TypedExprKind::MakeArray {
                        elems,
                        elem_ty: elem_ty.clone(),
                    },
                    ty: Ty::Array(Box::new(elem_ty), *count),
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
            ast::ExprKind::Closure { .. } => {
                self.diags.error(
                    "E_UNSUPPORTED_CLOSURE",
                    "standalone closures are implemented in Sprint 4 (closures are currently supported as arguments to `testing.rc_stats`, `testing.assert_no_leaks`, and `testing.expect_exit`)",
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
                    let local_expr = TypedExpr {
                        kind: TypedExprKind::Local(b.id, b.name),
                        ty: b.ty,
                        span: expr.span,
                    };
                    self.maybe_apply_smart_cast(expr, local_expr)
                } else if let Some((cty, cval)) =
                    self.resolve_const_path(&[name.clone()], expr.span)
                {
                    let kind = match cval {
                        ConstValue::Int(v) => TypedExprKind::IntLit {
                            neg: v < 0,
                            raw: v.unsigned_abs(),
                        },
                        ConstValue::Uint(v) => TypedExprKind::IntLit { neg: false, raw: v },
                        ConstValue::Float(v) => TypedExprKind::FloatLit(v),
                        ConstValue::Bool(b) => TypedExprKind::BoolLit(b),
                        ConstValue::Char(c) => TypedExprKind::CharLit(c),
                        ConstValue::Str(s) => TypedExprKind::StrLit(s),
                    };
                    TypedExpr {
                        kind,
                        ty: cty,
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
                if let Some((cty, cval)) = self.resolve_const_path(parts, expr.span) {
                    let kind = match cval {
                        ConstValue::Int(v) => TypedExprKind::IntLit {
                            neg: v < 0,
                            raw: v.unsigned_abs(),
                        },
                        ConstValue::Uint(v) => TypedExprKind::IntLit { neg: false, raw: v },
                        ConstValue::Float(v) => TypedExprKind::FloatLit(v),
                        ConstValue::Bool(b) => TypedExprKind::BoolLit(b),
                        ConstValue::Char(c) => TypedExprKind::CharLit(c),
                        ConstValue::Str(s) => TypedExprKind::StrLit(s),
                    };
                    return TypedExpr {
                        kind,
                        ty: cty,
                        span: expr.span,
                    };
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

                    // Propagate surviving smart-casts when one branch diverges (`Never`)!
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
                    // `if x == null { return ... }` -> `then_t` diverges, so `else_sc` (with `x != null`!)
                    // flows directly into the remainder of the enclosing block!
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
                            // Row extension `{ ..x, new_field: val }`: enforce `tail \ {new_field}`!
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
                Ty::Nominal { def_id, args } => {
                    // Per `LANGUAGE.md §3.3`, `{ ..nom, f: v }` produces an anonymous structural record
                    // (only allowed on non-opaque nominal records!).
                    if !self.check_nominal_row_accessible(def_id, base_ast.span) {
                        return TypedExpr {
                            kind: TypedExprKind::UnitLit,
                            ty: self.subst.fresh_var(),
                            span,
                        };
                    }
                    let NominalBodyKind::Record(nom_fields) =
                        self.instantiate_nominal_body(def_id, &args)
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
        type_args: &[ast::TypeExpr],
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

        let expected_tp_len = self.nominal_defs[def_id.0 as usize].type_params.len();
        let nom_args: Vec<Ty> = if type_args.is_empty() {
            (0..expected_tp_len).map(|_| self.subst.fresh_var()).collect()
        } else {
            if type_args.len() != expected_tp_len {
                self.diags.error(
                    "E_TYPE_ARITY",
                    format!(
                        "nominal type `{}` expects {} type argument(s), found {}",
                        self.nominal_defs[def_id.0 as usize].name,
                        expected_tp_len,
                        type_args.len()
                    ),
                    span,
                );
            }
            type_args.iter().map(|t| self.resolve_type_expr(t)).collect()
        };
        let nom_ty = Ty::Nominal {
            def_id,
            args: nom_args.clone(),
        };

        let NominalBodyKind::Record(nom_fields) = self.instantiate_nominal_body(def_id, &nom_args)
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
            Ty::Nominal { def_id, args } => {
                if !self.check_nominal_internals_accessible(
                    def_id,
                    span,
                    if for_mutation { "mutate field of" } else { "read field of" },
                ) {
                    return self.subst.fresh_var();
                }
                match self.instantiate_nominal_body(def_id, &args) {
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
                    // Open record row: constrain row to contain `field: ?T`!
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
                // HM row inference on unannotated parameter (`fn greet(entity) { entity.name }`)!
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

                // Short-circuit smart-cast narrowing (`x != null and x.len() > 0`, `x == null or x.len() == 0`)!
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

    fn check_call(
        &mut self,
        callee: &ast::Expr,
        type_args: &[ast::TypeExpr],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        // 1. Nominal newtype or nominal ADT constructor: `UserId(42)`, `Shape(#Circle(3.0))`, `Box[Int](42)`
        if let ast::ExprKind::TypeRef { path, type_args: ref_targs } = &callee.kind {
            let eff_targs = if !type_args.is_empty() {
                type_args
            } else {
                ref_targs.as_slice()
            };
            return self.check_nominal_tuple_ctor(path, eff_targs, args, span);
        }

        // 2. Module-qualified calls: `std::io::println(...)`, `std::testing::assert_eq(...)`, `other_mod::foo(...)`
        if let ast::ExprKind::Path(parts) = &callee.kind {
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
                if let Some(callee_id) = self.lookup_module_fn(&mod_key, fn_name, callee.span) {
                    return self.check_user_fn_call(callee_id, fn_name, type_args, args, span);
                }
            }
        }

        let ast::ExprKind::Ident(name) = &callee.kind else {
            self.diags.error(
                "E_INVALID_CALLEE",
                "indirect function calls are implemented in Sprint 4",
                callee.span,
            );
            return TypedExpr {
                kind: TypedExprKind::UnitLit,
                ty: self.subst.fresh_var(),
                span,
            };
        };

        // 3. Built-in pure intrinsics: `hash`, `to_str`, `panic`, `bit_*`, `shl`, `shr`.
        match name.as_str() {
            "hash" => {
                self.reject_mut_args(args);
                self.check_arity("hash", args.len(), 1, span);
                if let Some(a) = args.first() {
                    let ta = self.check_expr(&a.expr, None);
                    self.check_not_foreign_opaque_for_op(&ta.ty, span, "E_OPAQUE_HASH", "hash");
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

        // 4. User-defined function call (with polymorphic scheme instantiation & explicit `mut` check).
        let Some(callee_id) = self.lookup_fn_for_call(name, callee.span) else {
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

        self.check_user_fn_call(callee_id, name, type_args, args, span)
    }

    fn check_nominal_tuple_ctor(
        &mut self,
        path: &[String],
        type_args: &[ast::TypeExpr],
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

        let expected_tp_len = self.nominal_defs[def_id.0 as usize].type_params.len();
        let nom_args: Vec<Ty> = if type_args.is_empty() {
            (0..expected_tp_len).map(|_| self.subst.fresh_var()).collect()
        } else {
            if type_args.len() != expected_tp_len {
                self.diags.error(
                    "E_TYPE_ARITY",
                    format!(
                        "nominal type `{}` expects {} type argument(s), found {}",
                        self.nominal_defs[def_id.0 as usize].name,
                        expected_tp_len,
                        type_args.len()
                    ),
                    span,
                );
            }
            type_args.iter().map(|t| self.resolve_type_expr(t)).collect()
        };
        let nom_ty = Ty::Nominal {
            def_id,
            args: nom_args.clone(),
        };

        let inner_ty = match self.instantiate_nominal_body(def_id, &nom_args) {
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

    fn check_user_fn_call(
        &mut self,
        callee_id: FnId,
        name: &str,
        type_args: &[ast::TypeExpr],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        let callee_is_effectful = self.fn_sigs[callee_id.0 as usize].is_effectful;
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
                    format!(
                        "parameter {} of `{name}` is not `mut`; remove `mut` at call site",
                        idx + 1
                    ),
                    arg_ast.span,
                );
            }

            // For `mut` arguments, pass raw underlying variable (suppressing smart-cast unwrap)
            // and invalidate its smart-cast immediately!
            let prev_suppress = self.suppress_smart_cast;
            if param_is_mut {
                self.suppress_smart_cast = true;
            }
            let ta = self.check_expr(&arg_ast.expr, expected_ty.as_ref());
            self.suppress_smart_cast = prev_suppress;

            if let Some(id) = mut_local {
                self.smart_casts.invalidate_local(id);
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
        type_args: &[ast::TypeExpr],
        args: &[ast::CallArg],
        span: Span,
    ) -> TypedExpr {
        // 1. Associated type calls like `Vec.new[Int]()`, `Bytes.from(s)`, `Str.from_utf8(b)`, `RawVal.alloc(1)`.
        if let ast::ExprKind::TypeRef { path, .. } = &receiver.kind {
            return self.check_assoc_call(path, method, type_args, args, span);
        }

        // 2. Module-qualified call like `io.println(...)`, `testing.assert_eq(...)`, `other_mod.make_acc(...)`.
        if let ast::ExprKind::Ident(mod_name) = &receiver.kind
            && self.lookup_local_readonly(mod_name).is_none()
        {
            if let Some(path) = self.imported_modules[self.cur_module_id.0 as usize]
                .get(mod_name)
                .cloned()
            {
                if path == ["std", "io"] {
                    return self.check_io_call(&method.node, args, span);
                }
                if path == ["std", "testing"] {
                    return self.check_testing_call(&method.node, args, span);
                }
            }
            if let Some(callee_id) = self.lookup_module_fn(mod_name, &method.node, span) {
                return self.check_user_fn_call(callee_id, &method.node, type_args, args, span);
            }
        }

        let recv = self.check_expr(receiver, None);

        // 3. Built-in explicit downcasts: `x.trunc_to_<prim>()` and `x.try_to_<int>()`.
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

        // 4. Built-in methods (`.to_str()`, `.hash()`, `.inner()`, `Str`/`Bytes`/`Vec`/`Map`/`RawVal`/`Array`).
        let recv_ty_for_err = recv.ty.clone();
        if let Some(res) =
            self.check_builtin_method(receiver, recv.clone(), method, type_args, args, span)
        {
            return res;
        }

        // 5. Uniform Function Call Syntax (UFCS): `x.foo(a, b)` -> `foo(x, a, b)` (`LANGUAGE.md §3.6`).
        if let Some(callee_id) = self.lookup_fn_for_call(&method.node, method.span) {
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
            return self.check_user_fn_call(callee_id, &method.node, type_args, &full_args, span);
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
            // Non-opaque nominal record unifying with open row-polymorphic `{ f: T, ..r }`!
            (
                Ty::Nominal { def_id, args },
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
                Ty::Nominal { def_id, args },
            ) => self.unify_nominal_with_open_row(*def_id, args, fields, *rid, span),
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
        row_fields: &BTreeMap<String, RecordFieldTy>,
        row_tail: u32,
        span: Span,
    ) -> Result<Ty, ()> {
        if !self.check_nominal_row_accessible(def_id, span) {
            return Err(());
        }
        let NominalBodyKind::Record(nom_fields) = self.instantiate_nominal_body(def_id, args) else {
            return Err(());
        };
        let root = self.subst.find_record_row(row_tail);
        let lacks = self.subst.record_row_lacks(root);

        // Enforce lacks constraints (`r \ {f}`): none of the nominal record's extra fields
        // (fields NOT explicitly listed in `row_fields`) may appear in `r.lacks`!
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

        // Verify every field requested by `row_fields` against the nominal record!
        for (req_name, req_rf) in row_fields {
            if let Some((_, nom_rf)) = nom_fields.iter().find(|(n, _)| n == req_name) {
                if self.subst.unify_record_field(req_rf, nom_rf).is_err() {
                    return Err(());
                }
            } else if !req_rf.optional {
                return Err(());
            }
            // If `req_rf.optional == true` and absent from nominal record -> allowed (`null`)!
        }

        // Bind `root` directly to `Nominal { def_id, args, fields }` so Stage 3 monomorphizer
        // preserves nominal identity when no new fields are added, and flattens into a structural
        // record when row-extended (`{ ..x, tag: "v1" }`).
        let nom_fields_map: BTreeMap<String, RecordFieldTy> = nom_fields.into_iter().collect();
        self.subst.record_rows.insert(
            root,
            RecordRowState::Nominal {
                def_id,
                args: args.to_vec(),
                fields: nom_fields_map,
            },
        );
        Ok(Ty::Nominal {
            def_id,
            args: args.to_vec(),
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

    /// Site-local coercion check: `Never -> T`, `T -> T?`, variant subtyping,
    /// non-opaque nominal-to-row matching, lossless numeric widening, or exact unification.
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

fn collect_called_ident_names_in_block(block: &ast::Block, out: &mut HashSet<String>) {
    for s in &block.stmts {
        match &s.kind {
            ast::StmtKind::Let { value, .. }
            | ast::StmtKind::Assign { value, .. }
            | ast::StmtKind::Expr(value) => collect_called_ident_names_in_expr(value, out),
            ast::StmtKind::While { cond, body } => {
                collect_called_ident_names_in_expr(cond, out);
                collect_called_ident_names_in_block(body, out);
            }
            ast::StmtKind::WhileLet {
                scrutinee, body, ..
            } => {
                collect_called_ident_names_in_expr(scrutinee, out);
                collect_called_ident_names_in_block(body, out);
            }
            ast::StmtKind::For { iter, body, .. } => {
                collect_called_ident_names_in_expr(iter, out);
                collect_called_ident_names_in_block(body, out);
            }
        }
    }
    if let Some(t) = &block.tail_expr {
        collect_called_ident_names_in_expr(t, out);
    }
}

fn collect_called_ident_names_in_expr(expr: &ast::Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ast::ExprKind::Call { callee, args, .. } => {
            if let ast::ExprKind::Ident(n) = &callee.kind {
                out.insert(n.clone());
            } else if let ast::ExprKind::Path(ps) = &callee.kind {
                if let Some(last) = ps.last() {
                    out.insert(last.clone());
                }
            }
            collect_called_ident_names_in_expr(callee, out);
            for a in args {
                collect_called_ident_names_in_expr(&a.expr, out);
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
            out.insert(method.node.clone());
            collect_called_ident_names_in_expr(receiver, out);
            for a in args {
                collect_called_ident_names_in_expr(&a.expr, out);
            }
        }
        ast::ExprKind::Unary { expr: e, .. }
        | ast::ExprKind::Try(e)
        | ast::ExprKind::FieldAccess { receiver: e, .. }
        | ast::ExprKind::TupleIndex { receiver: e, .. }
        | ast::ExprKind::OptFieldAccess { receiver: e, .. }
        | ast::ExprKind::OptTupleIndex { receiver: e, .. }
        | ast::ExprKind::ArrayRepeat { elem: e, .. } => collect_called_ident_names_in_expr(e, out),
        ast::ExprKind::Binary { lhs, rhs, .. }
        | ast::ExprKind::Coalesce { lhs, rhs }
        | ast::ExprKind::Index {
            receiver: lhs,
            index: rhs,
        } => {
            collect_called_ident_names_in_expr(lhs, out);
            collect_called_ident_names_in_expr(rhs, out);
        }
        ast::ExprKind::Range { start, end, .. } => {
            if let Some(s) = start {
                collect_called_ident_names_in_expr(s, out);
            }
            if let Some(e) = end {
                collect_called_ident_names_in_expr(e, out);
            }
        }
        ast::ExprKind::Tag { args, .. }
        | ast::ExprKind::TupleLit(args)
        | ast::ExprKind::ArrayLit(args) => {
            for a in args {
                collect_called_ident_names_in_expr(a, out);
            }
        }
        ast::ExprKind::RecordLit { base, fields }
        | ast::ExprKind::NominalRecordLit { base, fields, .. } => {
            if let Some(b) = base {
                collect_called_ident_names_in_expr(b, out);
            }
            for f in fields {
                collect_called_ident_names_in_expr(&f.value, out);
            }
        }
        ast::ExprKind::InterpStr(parts) => {
            for p in parts {
                if let ast::InterpPart::Expr(e) = p {
                    collect_called_ident_names_in_expr(e, out);
                }
            }
        }
        ast::ExprKind::Block(b) | ast::ExprKind::Loop { body: b } | ast::ExprKind::Closure { body: b, .. } => {
            collect_called_ident_names_in_block(b, out);
        }
        ast::ExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            collect_called_ident_names_in_expr(cond, out);
            collect_called_ident_names_in_block(then_block, out);
            if let Some(el) = else_branch {
                collect_called_ident_names_in_expr(el, out);
            }
        }
        ast::ExprKind::IfLet {
            scrutinee,
            then_block,
            else_branch,
            ..
        } => {
            collect_called_ident_names_in_expr(scrutinee, out);
            collect_called_ident_names_in_block(then_block, out);
            if let Some(el) = else_branch {
                collect_called_ident_names_in_expr(el, out);
            }
        }
        ast::ExprKind::Match { scrutinee, arms } => {
            collect_called_ident_names_in_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_called_ident_names_in_expr(g, out);
                }
                collect_called_ident_names_in_expr(&arm.body, out);
            }
        }
        ast::ExprKind::Break { value } | ast::ExprKind::Return { value } => {
            if let Some(v) = value {
                collect_called_ident_names_in_expr(v, out);
            }
        }
        _ => {}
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

        let (_, diags4, db4) = check(
            r#"
fn ok() {
    let mut b = Bytes.from("hi")
    b.append(b)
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
