//! Strict subsumption partial order for UFCS & free-function overload resolution
//! and cross-module overload merging (`LANGUAGE.md §3.6`).
//!
//! Specificity hierarchy (strict subsumption `A` is more specific than `B` iff every
//! concrete receiver accepted by `A` is also accepted by `B`, and not vice versa):
//! 1. Exact nominal type (`Admin`)
//! 2. Closed structural record (`{ name: Str, role: Str }`)
//! 3. More-specific open row (`{ name: Str, role: Str, ..r }` > `{ name: Str, ..r }`;
//!    required `port: Int` > optional `port?: Int`; concrete `Int` > generic `T`)
//! 4. Less-specific open row (`{ name: Str, ..r }`)
//! 5. Unconstrained generic (`[T]`)
//!
//! Incomparable ties (e.g. `{ name, age, ..r }` vs `{ name, role, ..r }`) ALWAYS produce
//! `OverloadError::Ambiguous` (`E_AMBIGUOUS_CALL`) rather than breaking ties by declaration order.

use crate::const_eval::ConstDim;
use crate::{NominalBodyKind, NominalDef, RecordFieldTy, Ty, TypeSubst};
use bf_hir::FnId;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone)]
pub(crate) enum OverloadResolution {
    Unique(FnId),
    None,
    Ambiguous(Vec<FnId>),
}

/// Checks if a concrete or partially-inferred receiver type `recv` can match parameter pattern `param`.
pub(crate) fn receiver_matches_param(
    subst: &TypeSubst,
    nominal_defs: &[NominalDef],
    recv: &Ty,
    param: &Ty,
) -> bool {
    let mut tv_binds: HashMap<u32, Ty> = HashMap::new();
    let mut cv_binds: HashMap<u32, ConstDim> = HashMap::new();
    match_ty(subst, nominal_defs, recv, param, &mut tv_binds, &mut cv_binds)
}

pub(super) fn match_ty(
    subst: &TypeSubst,
    nominal_defs: &[NominalDef],
    recv: &Ty,
    param: &Ty,
    tv_binds: &mut HashMap<u32, Ty>,
    cv_binds: &mut HashMap<u32, ConstDim>,
) -> bool {
    let r = subst.resolve(recv);
    let p = subst.resolve(param);

    // Unconstrained type var in `param` accepts any type (checking consistency if repeated).
    if let Ty::Var(vid) = p {
        if let Some(prev) = tv_binds.get(&vid).cloned() {
            return types_compatible(subst, &r, &prev);
        }
        tv_binds.insert(vid, r);
        return true;
    }
    // Unconstrained type var in `recv` can still unify with anything.
    if matches!(r, Ty::Var(_)) {
        return true;
    }

    match (&r, &p) {
        (Ty::IntLit(_), Ty::Concrete(bf_hir::HirType::Int(_)))
        | (Ty::IntLit(_), Ty::IntLit(_)) => true,
        (Ty::FloatLit(_), Ty::Concrete(bf_hir::HirType::Float(_)))
        | (Ty::FloatLit(_), Ty::FloatLit(_)) => true,
        (Ty::Concrete(bf_hir::HirType::Int(a)), Ty::Concrete(bf_hir::HirType::Int(b))) => {
            a == b || crate::widening::can_widen(&bf_hir::HirType::Int(*a), &bf_hir::HirType::Int(*b))
        }
        (Ty::Concrete(bf_hir::HirType::Float(a)), Ty::Concrete(bf_hir::HirType::Float(b))) => {
            a == b || crate::widening::can_widen(&bf_hir::HirType::Float(*a), &bf_hir::HirType::Float(*b))
        }
        (Ty::Concrete(a), Ty::Concrete(b)) => a == b || crate::widening::can_widen(a, b),
        (Ty::Vec(a), Ty::Vec(b))
        | (Ty::Weak(a), Ty::Weak(b))
        | (Ty::RawVal(a), Ty::RawVal(b))
        | (Ty::CheckedOverflow(a), Ty::CheckedOverflow(b)) => {
            match_ty(subst, nominal_defs, a, b, tv_binds, cv_binds)
        }
        (Ty::Nullable(a), Ty::Nullable(b)) => {
            match_ty(subst, nominal_defs, a, b, tv_binds, cv_binds)
        }
        // Site-local `T -> T?` widening
        (non_null, Ty::Nullable(b)) if !matches!(non_null, Ty::Nullable(_)) => {
            match_ty(subst, nominal_defs, non_null, b, tv_binds, cv_binds)
        }
        (Ty::Handle(a, ka, va), Ty::Handle(b, kb, vb)) if a == b => {
            match_ty(subst, nominal_defs, ka, kb, tv_binds, cv_binds)
                && match_ty(subst, nominal_defs, va, vb, tv_binds, cv_binds)
        }
        (Ty::Map(ka, va), Ty::Map(kb, vb)) => {
            match_ty(subst, nominal_defs, ka, kb, tv_binds, cv_binds)
                && match_ty(subst, nominal_defs, va, vb, tv_binds, cv_binds)
        }
        (Ty::Range(ka, ea), Ty::Range(kb, eb)) if ka == kb => match (ea, eb) {
            (None, None) => true,
            (Some(a), Some(b)) => match_ty(subst, nominal_defs, a, b, tv_binds, cv_binds),
            _ => false,
        },
        (Ty::Tuple(ea), Ty::Tuple(eb)) if ea.len() == eb.len() => ea
            .iter()
            .zip(eb.iter())
            .all(|(a, b)| match_ty(subst, nominal_defs, a, b, tv_binds, cv_binds)),
        (Ty::Array(ea, la), Ty::Array(eb, lb)) => {
            match_const_dim(subst, la, lb, cv_binds)
                && match_ty(subst, nominal_defs, ea, eb, tv_binds, cv_binds)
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
        ) => {
            da == db
                && aa.len() == ab.len()
                && ca.len() == cb.len()
                && aa
                    .iter()
                    .zip(ab.iter())
                    .all(|(a, b)| match_ty(subst, nominal_defs, a, b, tv_binds, cv_binds))
                && ca
                    .iter()
                    .zip(cb.iter())
                    .all(|(a, b)| match_const_dim(subst, a, b, cv_binds))
        }
        // Non-opaque nominal record matching an open structural row `{ ..., ..r }` (`LANGUAGE.md §3.3`)
        (
            Ty::Nominal {
                def_id,
                args,
                const_args,
            },
            Ty::Record {
                fields: p_fields,
                tail: Some(p_tail),
            },
        ) => {
            let def = &nominal_defs[def_id.0 as usize];
            if def.is_opaque {
                return false;
            }
            let Some(nom_fields) = instantiate_nominal_record_fields(subst, def, args, const_args)
            else {
                return false;
            };
            let lacks = subst.record_row_lacks(*p_tail);
            record_fields_match(
                subst,
                nominal_defs,
                &nom_fields,
                None,
                p_fields,
                Some(&lacks),
                tv_binds,
                cv_binds,
            )
        }
        (
            Ty::Record {
                fields: r_fields,
                tail: r_tail,
            },
            Ty::Record {
                fields: p_fields,
                tail: p_tail,
            },
        ) => {
            let p_lacks = p_tail.map(|t| subst.record_row_lacks(t));
            record_fields_match(
                subst,
                nominal_defs,
                r_fields,
                *r_tail,
                p_fields,
                p_lacks.as_ref(),
                tv_binds,
                cv_binds,
            )
        }
        (
            Ty::Variant {
                arms: ra,
                open_var: ro,
            },
            Ty::Variant {
                arms: pa,
                open_var: po,
            },
        ) => {
            for (tag, r_ps) in ra {
                if let Some(p_ps) = pa.get(tag) {
                    if r_ps.len() != p_ps.len()
                        || !r_ps
                            .iter()
                            .zip(p_ps.iter())
                            .all(|(a, b)| match_ty(subst, nominal_defs, a, b, tv_binds, cv_binds))
                    {
                        return false;
                    }
                } else if po.is_none() {
                    return false;
                }
            }
            if ro.is_some() && po.is_none() {
                return false;
            }
            true
        }
        (
            Ty::Fn {
                params: rp,
                ret: rr,
                ..
            },
            Ty::Fn {
                params: pp,
                ret: pr,
                ..
            },
        ) => {
            rp.len() == pp.len()
                && rp
                    .iter()
                    .zip(pp.iter())
                    .all(|(a, b)| match_ty(subst, nominal_defs, a, b, tv_binds, cv_binds))
                && match_ty(subst, nominal_defs, rr, pr, tv_binds, cv_binds)
        }
        _ => false,
    }
}

fn match_const_dim(
    subst: &TypeSubst,
    actual: &ConstDim,
    param: &ConstDim,
    cv_binds: &mut HashMap<u32, ConstDim>,
) -> bool {
    let a = subst.resolve_const_dim_lossy(actual);
    let p = subst.resolve_const_dim_lossy(param);
    match (&a, &p) {
        (_, ConstDim::Var(vid)) => {
            if let Some(prev) = cv_binds.get(vid) {
                prev == &a
            } else {
                cv_binds.insert(*vid, a);
                true
            }
        }
        (ConstDim::Var(_), _) => true,
        (ConstDim::Concrete(x), ConstDim::Concrete(y)) => x == y,
        _ => a == p,
    }
}

fn types_compatible(subst: &TypeSubst, a: &Ty, b: &Ty) -> bool {
    let ra = subst.resolve(a);
    let rb = subst.resolve(b);
    ra == rb
}

#[allow(clippy::too_many_arguments)]
fn record_fields_match(
    subst: &TypeSubst,
    nominal_defs: &[NominalDef],
    r_fields: &BTreeMap<String, RecordFieldTy>,
    r_tail: Option<u32>,
    p_fields: &BTreeMap<String, RecordFieldTy>,
    p_lacks: Option<&BTreeSet<String>>,
    tv_binds: &mut HashMap<u32, Ty>,
    cv_binds: &mut HashMap<u32, ConstDim>,
) -> bool {
    // Every field required by `p_fields` must be present in `r_fields` (unless `r` is open or `p`'s field is optional).
    for (fname, pf) in p_fields {
        if let Some(rf) = r_fields.get(fname) {
            if !pf.optional && rf.optional {
                // Parameter requires non-optional `f: T`, receiver has optional `f?: T` -> mismatch unless T is already nullable
                if !match_ty(subst, nominal_defs, &rf.ty, &pf.ty, tv_binds, cv_binds) {
                    return false;
                }
            } else if !match_ty(subst, nominal_defs, &rf.ty, &pf.ty, tv_binds, cv_binds) {
                return false;
            }
        } else if !pf.optional {
            // Required field absent from `r_fields`
            if r_tail.is_none() {
                return false;
            }
        }
    }
    // Every extra field in `r_fields` not in `p_fields`:
    for fname in r_fields.keys() {
        if !p_fields.contains_key(fname) {
            let Some(lacks) = p_lacks else {
                // `p` is a closed record — extra fields are rejected!
                return false;
            };
            if lacks.contains(fname) {
                return false;
            }
        }
    }
    // If `r` is open and `p` is closed, `r` does not strictly match `p`.
    if r_tail.is_some() && p_lacks.is_none() {
        return false;
    }
    true
}

fn instantiate_nominal_record_fields(
    subst: &TypeSubst,
    def: &NominalDef,
    args: &[Ty],
    const_args: &[ConstDim],
) -> Option<BTreeMap<String, RecordFieldTy>> {
    let NominalBodyKind::Record(fields) = &def.body else {
        return None;
    };
    let mut tv_map = HashMap::new();
    for (&vid, arg) in def.type_param_vars.iter().zip(args.iter()) {
        tv_map.insert(vid, subst.resolve(arg));
    }
    let mut cv_map = HashMap::new();
    for (&cid, carg) in def.const_param_vars.iter().zip(const_args.iter()) {
        cv_map.insert(cid, subst.resolve_const_dim_lossy(carg));
    }
    let mut out = BTreeMap::new();
    for (name, rf) in fields {
        let mut ty = subst_simple_ty(subst, &rf.ty, &tv_map, &cv_map);
        if rf.optional {
            ty = Ty::nullable(ty);
        }
        out.insert(
            name.clone(),
            RecordFieldTy {
                ty,
                optional: rf.optional,
            },
        );
    }
    Some(out)
}

fn subst_simple_ty(
    subst: &TypeSubst,
    ty: &Ty,
    tv_map: &HashMap<u32, Ty>,
    cv_map: &HashMap<u32, ConstDim>,
) -> Ty {
    match subst.resolve(ty) {
        Ty::Var(id) => tv_map.get(&id).cloned().unwrap_or(Ty::Var(id)),
        Ty::Vec(i) => Ty::Vec(Box::new(subst_simple_ty(subst, &i, tv_map, cv_map))),
        Ty::Handle(kind, a, b) => Ty::Handle(
            kind,
            Box::new(subst_simple_ty(subst, &a, tv_map, cv_map)),
            Box::new(subst_simple_ty(subst, &b, tv_map, cv_map)),
        ),
        Ty::Map(k, v) => Ty::Map(
            Box::new(subst_simple_ty(subst, &k, tv_map, cv_map)),
            Box::new(subst_simple_ty(subst, &v, tv_map, cv_map)),
        ),
        Ty::Weak(i) => Ty::Weak(Box::new(subst_simple_ty(subst, &i, tv_map, cv_map))),
        Ty::RawVal(i) => Ty::RawVal(Box::new(subst_simple_ty(subst, &i, tv_map, cv_map))),
        Ty::Nullable(i) => Ty::nullable(subst_simple_ty(subst, &i, tv_map, cv_map)),
        Ty::Array(e, d) => Ty::Array(
            Box::new(subst_simple_ty(subst, &e, tv_map, cv_map)),
            d.substitute_vars(cv_map),
        ),
        Ty::Tuple(es) => Ty::Tuple(
            es.iter()
                .map(|e| subst_simple_ty(subst, e, tv_map, cv_map))
                .collect(),
        ),
        Ty::Nominal {
            def_id,
            args,
            const_args,
        } => Ty::Nominal {
            def_id,
            args: args
                .iter()
                .map(|a| subst_simple_ty(subst, a, tv_map, cv_map))
                .collect(),
            const_args: const_args
                .iter()
                .map(|c| c.substitute_vars(cv_map))
                .collect(),
        },
        other => other,
    }
}

/// Returns `true` if receiver pattern `a` is subsumed by (at least as specific as) `b` (`a <= b`),
/// meaning every concrete type accepted by `a` is also accepted by `b`.
pub(crate) fn subsumes(
    subst: &TypeSubst,
    nominal_defs: &[NominalDef],
    a: &Ty,
    b: &Ty,
) -> bool {
    let ra = subst.resolve(a);
    let rb = subst.resolve(b);

    // Unconstrained generic `b = Var(_)` accepts everything.
    if matches!(rb, Ty::Var(_)) {
        return true;
    }
    if matches!(ra, Ty::Var(_)) {
        return false;
    }

    match (&ra, &rb) {
        // Unconstrained literals nested inside structural receivers take the
        // language default at dispatch, just like top-level literal receivers.
        (Ty::IntLit(_), Ty::Concrete(bf_hir::HirType::Int(bf_hir::IntKind::I64)))
        | (Ty::FloatLit(_), Ty::Concrete(bf_hir::HirType::Float(bf_hir::FloatKind::F64))) => true,
        (Ty::Concrete(ca), Ty::Concrete(cb)) => ca == cb,
        (Ty::Vec(ea), Ty::Vec(eb))
        | (Ty::Weak(ea), Ty::Weak(eb))
        | (Ty::RawVal(ea), Ty::RawVal(eb))
        | (Ty::Nullable(ea), Ty::Nullable(eb))
        | (Ty::CheckedOverflow(ea), Ty::CheckedOverflow(eb)) => {
            subsumes(subst, nominal_defs, ea, eb)
        }
        (Ty::Handle(a, ka, va), Ty::Handle(b, kb, vb)) if a == b => {
            subsumes(subst, nominal_defs, ka, kb) && subsumes(subst, nominal_defs, va, vb)
        }
        (Ty::Map(ka, va), Ty::Map(kb, vb)) => {
            subsumes(subst, nominal_defs, ka, kb) && subsumes(subst, nominal_defs, va, vb)
        }
        (Ty::Tuple(ea), Ty::Tuple(eb)) if ea.len() == eb.len() => ea
            .iter()
            .zip(eb.iter())
            .all(|(x, y)| subsumes(subst, nominal_defs, x, y)),
        (Ty::Array(ea, la), Ty::Array(eb, lb)) => {
            const_subsumes(subst, la, lb) && subsumes(subst, nominal_defs, ea, eb)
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
        ) => {
            da == db
                && aa.len() == ab.len()
                && ca.len() == cb.len()
                && aa
                    .iter()
                    .zip(ab.iter())
                    .all(|(x, y)| subsumes(subst, nominal_defs, x, y))
                && ca
                    .iter()
                    .zip(cb.iter())
                    .all(|(x, y)| const_subsumes(subst, x, y))
        }
        // Non-opaque nominal record `<=` open structural row `{ ..., ..r }`
        (
            Ty::Nominal {
                def_id,
                args,
                const_args,
            },
            Ty::Record {
                fields: fb,
                tail: Some(tb),
            },
        ) => {
            let def = &nominal_defs[def_id.0 as usize];
            if def.is_opaque {
                return false;
            }
            let Some(nom_fields) = instantiate_nominal_record_fields(subst, def, args, const_args)
            else {
                return false;
            };
            let lacks_b = subst.record_row_lacks(*tb);
            record_subsumes(subst, nominal_defs, &nom_fields, None, fb, Some(&lacks_b))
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
        ) => {
            let lacks_a = ta.map(|t| subst.record_row_lacks(t));
            let lacks_b = tb.map(|t| subst.record_row_lacks(t));
            record_subsumes(
                subst,
                nominal_defs,
                fa,
                lacks_a.as_ref(),
                fb,
                lacks_b.as_ref(),
            )
        }
        _ => false,
    }
}

fn const_subsumes(subst: &TypeSubst, a: &ConstDim, b: &ConstDim) -> bool {
    let ra = subst.resolve_const_dim_lossy(a);
    let rb = subst.resolve_const_dim_lossy(b);
    if matches!(rb, ConstDim::Var(_)) {
        return true;
    }
    if matches!(ra, ConstDim::Var(_)) {
        return false;
    }
    ra == rb
}

fn record_subsumes(
    subst: &TypeSubst,
    nominal_defs: &[NominalDef],
    fa: &BTreeMap<String, RecordFieldTy>,
    lacks_a: Option<&BTreeSet<String>>,
    fb: &BTreeMap<String, RecordFieldTy>,
    lacks_b: Option<&BTreeSet<String>>,
) -> bool {
    // An open row `a` is never subsumed by a closed row `b`.
    if lacks_a.is_some() && lacks_b.is_none() {
        return false;
    }
    // Every field required/named in `b` must be satisfied by `a`:
    for (fname, f_b) in fb {
        if let Some(f_a) = fa.get(fname) {
            // Optional `f?: T` in `a` is LESS specific than required `f: T` in `b`!
            if f_a.optional && !f_b.optional {
                return false;
            }
            // If `a` has required `f: T` and `b` has optional `f?: T` (whose stored `ty` is `T?`),
            // compare `f_a.ty` against `f_b.ty` (or unwrapped `T` when `f_b.optional`).
            let field_ok = if !f_a.optional && f_b.optional {
                if let Ty::Nullable(inner_b) = subst.resolve(&f_b.ty) {
                    subsumes(subst, nominal_defs, &f_a.ty, &inner_b)
                        || subsumes(subst, nominal_defs, &f_a.ty, &f_b.ty)
                } else {
                    subsumes(subst, nominal_defs, &f_a.ty, &f_b.ty)
                }
            } else {
                subsumes(subst, nominal_defs, &f_a.ty, &f_b.ty)
            };
            if !field_ok {
                return false;
            }
        } else if !f_b.optional {
            // `b` requires `fname`, but `a` doesn't require it.
            return false;
        } else {
            // `b` has optional `fname?: T`, `a` doesn't mention `fname`:
            // OK only if `a` is closed (cannot contain a conflicting type for `fname`) or explicitly lacks `fname`.
            if let Some(la) = lacks_a
                && !la.contains(fname)
            {
                return false;
            }
        }
    }
    // If `b` is closed, `a` cannot have extra fields not in `b`.
    if lacks_b.is_none() {
        for fname in fa.keys() {
            if !fb.contains_key(fname) {
                return false;
            }
        }
    } else if let Some(lb) = lacks_b {
        // Any field explicitly lacked by `b` must also be absent from `a` (not in `fa`, and lacked by `a` if open).
        for lacked in lb {
            if !fb.contains_key(lacked) {
                if fa.contains_key(lacked) {
                    return false;
                }
                if let Some(la) = lacks_a
                    && !la.contains(lacked)
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Strict subsumption `a < b`: `a <= b` and NOT `b <= a`.
pub(crate) fn strictly_more_specific(
    subst: &TypeSubst,
    nominal_defs: &[NominalDef],
    a: &Ty,
    b: &Ty,
) -> bool {
    subsumes(subst, nominal_defs, a, b) && !subsumes(subst, nominal_defs, b, a)
}

/// Returns `true` if two function receiver signatures are equivalent (mutually subsuming),
/// meaning they collide and cannot coexist in the same UFCS overload set (`LANGUAGE.md §2.4, §3.6`).
pub(crate) fn receiver_signatures_collide(
    subst: &TypeSubst,
    nominal_defs: &[NominalDef],
    a: Option<&Ty>,
    b: Option<&Ty>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ta), Some(tb)) => {
            subsumes(subst, nominal_defs, ta, tb) && subsumes(subst, nominal_defs, tb, ta)
        }
        _ => false,
    }
}

/// Resolves the most-specific matching overload among `candidates` for receiver type `recv_ty`.
pub(crate) fn resolve_overload(
    subst: &TypeSubst,
    nominal_defs: &[NominalDef],
    candidates: &[(FnId, Option<Ty>)],
    recv_ty: &Ty,
) -> OverloadResolution {
    let matching: Vec<(FnId, Ty)> = candidates
        .iter()
        .filter_map(|(id, p0)| {
            let p_ty = p0.as_ref()?;
            // An open row cannot assume fields supplied only by later callers.
            let applicable = if matches!(subst.resolve(recv_ty), Ty::Record { tail: Some(_), .. }) {
                subsumes(subst, nominal_defs, recv_ty, p_ty)
            } else {
                receiver_matches_param(subst, nominal_defs, recv_ty, p_ty)
            };
            if applicable {
                Some((*id, p_ty.clone()))
            } else {
                None
            }
        })
        .collect();

    if matching.is_empty() {
        return OverloadResolution::None;
    }
    if matching.len() == 1 {
        return OverloadResolution::Unique(matching[0].0);
    }

    // Minimal elements under strict subsumption (`a < b` means `a` is strictly more specific than `b`):
    // keep only candidates not strictly beaten by another matching candidate.
    let mut best: Vec<(FnId, &Ty)> = Vec::new();
    for (i, (id_i, ty_i)) in matching.iter().enumerate() {
        let beaten = matching.iter().enumerate().any(|(j, (_, ty_j))| {
            i != j && strictly_more_specific(subst, nominal_defs, ty_j, ty_i)
        });
        if !beaten {
            best.push((*id_i, ty_i));
        }
    }

    if best.len() == 1 {
        OverloadResolution::Unique(best[0].0)
    } else {
        OverloadResolution::Ambiguous(best.into_iter().map(|(id, _)| id).collect())
    }
}
