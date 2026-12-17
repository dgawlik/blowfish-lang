//! Validate foreign layouts before specialization. Nominal identity matters
//! even when two record declarations happen to have equal field layouts.
use super::*;
impl TypeChecker<'_> {
    pub(super) fn foreign(&self, i: usize) -> Option<ForeignSig> {
        let sig = &self.fn_sigs[i];
        self.sources[sig.module_id.0 as usize]
            .items
            .iter()
            .find_map(|it| {
                let ast::Item::Fn(f) = it else { return None };
                if f.span != sig.span || sig.is_closure {
                    return None;
                }
                let abi = f.foreign.as_ref()?;
                Some(ForeignSig {
                    symbol: f.name.node.clone(),
                    export: abi.export,
                    source: abi.source.clone(),
                    refs: f.refs.clone(),
                })
            })
    }
    pub(super) fn repr_c(&self, id: NominalDefId) -> bool {
        let d = &self.nominal_defs[id.0 as usize];
        self.sources[d.module_id.0 as usize]
            .items
            .iter()
            .any(|item| matches!(item,ast::Item::Type(t) if t.repr_c && t.name.node==d.name))
    }
    fn abi_type(&self, t: &Ty, rust: bool, seen: &mut HashSet<NominalDefId>) -> bool {
        match t {
            Ty::Concrete(
                HirType::Int(_) | HirType::Float(_) | HirType::Bool | HirType::RawPtr(_),
            ) => true,
            Ty::Concrete(HirType::Str | HirType::Bytes | HirType::Char | HirType::Unit) => rust,
            Ty::Nullable(v) => {
                if rust {
                    self.abi_type(v, true, seen)
                } else {
                    matches!(v.as_ref(), Ty::Concrete(HirType::RawPtr(_)))
                }
            }
            Ty::Array(v, ConstDim::Concrete(n)) => *n > 0 && self.abi_type(v, false, seen),
            Ty::Nominal { def_id, .. } if self.repr_c(*def_id) && seen.insert(*def_id) => {
                let ok = match &self.nominal_defs[def_id.0 as usize].body {
                    NominalBodyKind::Record(fields) => {
                        !fields.is_empty()
                            && fields
                                .iter()
                                .all(|(_, f)| !f.optional && self.abi_type(&f.ty, false, seen))
                    }
                    _ => false,
                };
                seen.remove(def_id);
                ok
            }
            Ty::Variant {
                arms,
                open_var: None,
            } if rust => {
                arms.len() == 2
                    && ["Ok", "Err"].iter().all(|k| {
                        arms.get(*k)
                            .is_some_and(|p| p.len() == 1 && self.abi_type(&p[0], true, seen))
                    })
            }
            _ => false,
        }
    }
    pub(super) fn validate_repr(&mut self, td: &ast::TypeDecl, id: NominalDefId) {
        if td.repr_c
            && (!td.type_params.is_empty()
                || !self.abi_type(
                    &Ty::Nominal {
                        def_id: id,
                        args: vec![],
                        const_args: vec![],
                    },
                    false,
                    &mut HashSet::new(),
                ))
        {
            self.diags.error(
                "E_REPR_C",
                "repr(C) requires a concrete, non-recursive record of C-compatible fields",
                td.span,
            )
        }
    }
    pub(super) fn validate_foreign(&mut self, f: &ast::FnDecl, idx: usize) {
        let Some(ext) = &f.foreign else {
            if !f.refs.is_empty() {
                self.diags
                    .error("E_FFI_REF", "ref parameters require extern", f.span)
            }
            return;
        };
        let sig = &self.fn_sigs[idx];
        let rust = ext.abi == "rust";

        if !f.type_params.is_empty()
            || f.assoc_type.is_some()
            || f.params.iter().any(|p| p.ty.is_none())
            || f.refs.iter().any(|&i| f.params[i].is_mut)
            || ext.source.as_ref().is_some_and(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
        {
            self.diags.error("E_FFI_SIGNATURE","foreign functions require concrete typed parameters, a valid source and disjoint ref/mut modes",f.span)
        }
        let valid = |t: &Ty| self.abi_type(t, rust, &mut HashSet::new());
        if sig.params.iter().any(|(_, _, _, t)| !valid(t))
            || !(valid(&sig.ret_ty) || sig.ret_ty == Ty::unit())
        {
            self.diags.error("E_FFI_TYPE","unsupported foreign signature. C accepts scalars, RawPtr and repr(C) records. Use extern rust for buffers and Result",f.span)
        }
    }
}
