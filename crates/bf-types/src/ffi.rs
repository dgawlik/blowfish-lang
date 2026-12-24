//! Foreign Function Interface (FFI) metadata lookup and ABI validation prior to
//! monomorphization.
//!
//! Foreign layouts are validated before specialization so invalid `repr(C)` records
//! and `extern` signatures fail early with clear diagnostics. Nominal identity is
//! preserved throughout validation even when two distinct record declarations share
//! identical field layouts.
//!
//! This module extends [`TypeChecker`] with:
//! - AST lookup helpers ([`TypeChecker::foreign`], [`TypeChecker::repr_c`]) consumed
//!   during HIR monomorphization.
//! - Recursive ABI legality checking ([`TypeChecker::abi_type`]) distinguishing the
//!   C ABI from the richer `extern "rust"` ABI.
//! - Diagnostic validation passes ([`TypeChecker::validate_repr`],
//!   [`TypeChecker::validate_foreign`]) invoked after nominal bodies and function
//!   signatures are resolved.
use super::*;
impl TypeChecker<'_> {
    /// Looks up the foreign ABI metadata for the function signature at index `i`.
    ///
    /// Scans top-level [`ast::Item::Fn`] items in the signature's defining module
    /// for a matching source span, explicitly skipping closures.
    ///
    /// # Arguments
    /// - `i`: Index into `self.fn_sigs`.
    ///
    /// # Returns
    /// `Some(ForeignSig)` populated from the AST declaration's linker name, export
    /// flag, optional source crate/module name, and `ref` parameter indices; `None`
    /// if the function is a closure, is not a top-level `Item::Fn`, or is not
    /// declared `extern`.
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
    /// Reports whether the nominal type `id` is annotated with `repr(C)`.
    ///
    /// Matches the nominal definition's name against top-level [`ast::Item::Type`]
    /// declarations in its defining module.
    ///
    /// # Arguments
    /// - `id`: Identifier of the nominal definition in `self.nominal_defs`.
    ///
    /// # Returns
    /// `true` if the corresponding type declaration carries `repr(C)`, `false` otherwise.
    pub(super) fn repr_c(&self, id: NominalDefId) -> bool {
        let d = &self.nominal_defs[id.0 as usize];
        self.sources[d.module_id.0 as usize]
            .items
            .iter()
            .any(|item| matches!(item,ast::Item::Type(t) if t.repr_c && t.name.node==d.name))
    }
    /// Recursively checks whether `t` is legal across a foreign ABI boundary.
    ///
    /// Two ABI tiers are recognized:
    /// - **C ABI (`rust == false`)**: accepts integer/float scalars, `Bool`, `RawPtr`,
    ///   nullable `RawPtr`, non-empty fixed-size arrays of C-compatible elements, and
    ///   non-empty, non-recursive `repr(C)` records whose fields are all required and
    ///   C-compatible.
    /// - **Rust ABI (`rust == true`)**: additionally accepts `Str`, `Array[u8]`, `Char`,
    ///   `Unit`, nullable Rust-ABI types, and closed two-arm `#Ok(T)` / `#Err(E)`
    ///   variants (representing `Result<T, E>`).
    ///
    /// # Arguments
    /// - `t`: Internal Hindley-Milner type to validate.
    /// - `rust`: `true` to validate under `extern "rust"`, `false` for C ABI layout.
    /// - `seen`: Active DFS recursion path of `NominalDefId`s used to detect cyclic
    ///   `repr(C)` records.
    ///
    /// # Returns
    /// `true` if `t` and all nested component types satisfy the selected ABI rules;
    /// `false` otherwise.
    fn abi_type(&self, t: &Ty, rust: bool, seen: &mut HashSet<NominalDefId>) -> bool {
        match t {
            Ty::Concrete(
                HirType::Int(_) | HirType::Float(_) | HirType::Bool | HirType::RawPtr(_),
            ) => true,
            Ty::Concrete(HirType::Str | HirType::Char | HirType::Unit) => rust,
            Ty::DynArray(inner) => {
                rust && matches!(self.subst.resolve(inner), Ty::Concrete(HirType::Int(IntKind::U8)))
            }
            Ty::Nullable(v) => {
                if rust {
                    self.abi_type(v, true, seen)
                } else {
                    // C ABI only models nullability for raw pointers (nullable pointer niche).
                    matches!(v.as_ref(), Ty::Concrete(HirType::RawPtr(_)))
                }
            }
            // Fixed-size arrays always lay out elements contiguously under C ABI rules.
            Ty::Array(v, ConstDim::Concrete(n)) => *n > 0 && self.abi_type(v, false, seen),
            Ty::Nominal { def_id, .. } if self.repr_c(*def_id) && seen.insert(*def_id) => {
                // Only non-empty, non-optional records qualify as `repr(C)`; ADTs and newtypes are rejected.
                let ok = match &self.nominal_defs[def_id.0 as usize].body {
                    NominalBodyKind::Record(fields) => {
                        !fields.is_empty()
                            && fields
                                .iter()
                                .all(|(_, f)| !f.optional && self.abi_type(&f.ty, false, seen))
                    }
                    _ => false,
                };
                // Remove on unwind so shared (diamond) non-cyclic `repr(C)` fields remain valid
                // while true recursive cycles are rejected by `seen.insert`.
                seen.remove(def_id);
                ok
            }
            Ty::Variant {
                arms,
                open_var: None,
            } if rust => {
                // Closed `#Ok(T) | #Err(E)` maps directly onto Rust's `Result<T, E>`.
                arms.len() == 2
                    && ["Ok", "Err"].iter().all(|k| {
                        arms.get(*k)
                            .is_some_and(|p| p.len() == 1 && self.abi_type(&p[0], true, seen))
                    })
            }
            _ => false,
        }
    }
    /// Validates that a `repr(C)` nominal type declaration has a concrete, non-recursive
    /// C-compatible record layout.
    ///
    /// Called after nominal bodies are resolved and before monomorphization. Non-`repr(C)`
    /// declarations are ignored.
    ///
    /// # Arguments
    /// - `td`: AST declaration for the nominal type.
    /// - `id`: Resolved [`NominalDefId`] corresponding to `td`.
    ///
    /// # Diagnostics
    /// Emits `E_REPR_C` if `td.repr_c` is set and the declaration either has generic
    /// type/const parameters or fails [`Self::abi_type`] under the C ABI.
    pub(super) fn validate_repr(&mut self, td: &ast::TypeDecl, id: NominalDefId) {
        // Generic `repr(C)` declarations are rejected up front, so empty type/const args
        // accurately represent the validated nominal instance.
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
    /// Validates an `extern` function declaration's signature constraints and ABI types,
    /// and rejects `ref` parameter modifiers on non-`extern` functions.
    ///
    /// Called after resolving parameter and return types for function signature `idx`.
    /// Non-foreign functions exit early after verifying `f.refs` is empty.
    ///
    /// # Arguments
    /// - `f`: AST function declaration being validated.
    /// - `idx`: Index of the corresponding resolved signature in `self.fn_sigs`.
    ///
    /// # Diagnostics
    /// - `E_FFI_REF`: A non-`extern` function uses `ref` parameters.
    /// - `E_FFI_SIGNATURE`: An `extern` function is generic, is an associated function,
    ///   has untyped parameters, combines `ref` and `mut` on the same parameter, or
    ///   specifies an invalid `source` name (empty or containing characters outside ASCII
    ///   alphanumerics, `-`, and `_`).
    /// - `E_FFI_TYPE`: Any parameter type is incompatible with the selected ABI
    ///   (`"rust"` vs. C), or the return type is neither ABI-compatible nor `Unit`
    ///   (permitted in the C ABI to represent `void`).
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

        // Both signature-level and type-level checks run so callers receive all FFI errors in one pass.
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
        // `Ty::unit()` is permitted specifically in return position to model C `void`.
        if sig.params.iter().any(|(_, _, _, t)| !valid(t))
            || !(valid(&sig.ret_ty) || sig.ret_ty == Ty::unit())
        {
            self.diags.error("E_FFI_TYPE","unsupported foreign signature. C accepts scalars, RawPtr and repr(C) records. Use extern rust for buffers and Result",f.span)
        }
    }
}
