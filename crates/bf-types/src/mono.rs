//! Stage 3 Monomorphizer & Concrete Layout Lowering (`LANGUAGE.md §3.9, §8.1, §8.2`).
//!
//! Specializes polymorphic functions, row-polymorphic record/variant functions, and generic
//! nominal types (`type Box[T]`, `type TreeNode[T]`, etc.) from Stage 2 typed AST into a
//! concrete [`HirProgram`] ready for borrow analysis, Perceus RC insertion, and codegen.
//!
//! # Pipeline Overview (`Monomorphizer::run`)
//! 0. **Constants**: Finalize immortal `.rodata` constant entries into [`HirConstEntry`]s.
//! 1. **Seeding**: Enqueue all monomorphic, non-closure functions in declaration order
//!    (skipping private helpers in reflection modules unless actually referenced), keeping
//!    original names and `FnId`s deterministic for Sprint 1/2 goldens and test discovery.
//! 2. **Worklist Specialization**: Drain [`PendingMono`] tasks until every reachable generic
//!    function, closure, interface selection, reflection expansion (`reflect`), and dynamic
//!    dispatch adapter is lowered to concrete HIR.
//! 3. **Effect Propagation & Remapping**: Propagate inferred effects across the specialized
//!    call graph to a fixed point, validate purity and effect ceilings, then reorder functions
//!    in declaration order (with synthesized adapters appended) and remap every `FnId`.
//! 4. **Expect-Exit Thunks**: Materialize `testing.expect_exit` thunks and any newly reachable
//!    specializations or adapters they trigger.
//! 5. **`main` Validation**: Enforce allowed parameter and return types on the root `main`.
//! 6. **Layout Finalization**: Invoke [`bf_hir::finalize_program_layouts`] to detect recursive
//!    nominal cycles and enforce hybrid `<= 32B` unboxed vs `> 32B` (or recursive)
//!    Perceus-boxed layouts.
//!
//! # Key Lowerings & Guarantees
//! - Lowers absent optional record fields (`port?: Int` omitted by caller) to constant `null`,
//!   and present non-null fields (`port: Int`) to `MakeSome(FieldAccess)` via `wrap_widen`.
//! - Lowers structural row extension (`{ ..x, extra: 1 }`) and nominal-to-structural record
//!   updates in free row-polymorphic functions while preserving same-layout `RecordUpdate`
//!   nodes for FBIP in-place reuse.
//! - Rejects infinite polymorphic recursion (`E_POLY_RECURSION`) via both call-depth and
//!   concrete type-size budgets.
//! - Expands structural reflection (`mod reflect`) strictly after type/row substitution so
//!   only ordinary typed HIR reaches downstream stages.

use crate::const_eval::ConstDim;
use crate::{
    CallInst, GenericParamSpec, NominalBodyKind, NominalDefId, RecordRowState, Ty,
    TypeChecker, TypedBlock, TypedCallArg, TypedExpr, TypedExprKind, TypedFieldStep, TypedMatchArm,
    TypedPattern, TypedPatternKind, TypedStmt, VariantRowState,
};
use bf_diagnostics::{SourceId, Span};
use bf_hir::*;
use std::collections::{BTreeMap, HashMap, HashSet};

mod reflect;

/// Maximum specialization call depth before reporting `E_POLY_RECURSION`.
const MAX_MONO_DEPTH: usize = 64;
// Bound exponential type growth independently of call depth. Shallow records
// can have hundreds of fields without making recursive type walks deeper.
/// Maximum total AST node count permitted in any concrete type argument.
const MAX_TYPE_NODES: usize = 1024;
/// Maximum structural nesting depth permitted in any concrete type argument.
const MAX_TYPE_DEPTH: usize = 256;

/// Concrete instantiation of an open record row variable during Stage 3 specialization.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum MonoRecordRow {
    /// Bound to a concrete non-opaque nominal record (`ServerConfig`, `TreeNode[Int]`).
    Nominal(HirNominalRef),
    /// Bound to concrete anonymous structural fields in canonical sorted order.
    Fields(BTreeMap<String, HirType>),
}

/// Concrete substitution environment for specializing one polymorphic function instance.
///
/// Maps generalized Stage 2 scheme variables (types, const dimensions, open record rows,
/// and open variant rows) to their resolved Stage 3 concrete equivalents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MonoSubst {
    /// Concrete bindings for type parameter variables (`?T`).
    pub type_vars: BTreeMap<u32, HirType>,
    /// Concrete evaluated values for const generic dimension variables.
    pub const_vars: BTreeMap<u32, usize>,
    /// Concrete bindings for open record row variables.
    pub record_rows: BTreeMap<u32, MonoRecordRow>,
    /// Concrete arm maps for open variant row variables.
    pub variant_rows: BTreeMap<u32, BTreeMap<String, Vec<HirType>>>,
}

/// Hashable memoization key uniquely identifying one monomorphized function instance.
///
/// Converts [`MonoSubst`]'s `BTreeMap` entries into sorted `Vec`s so specialization lookup
/// in `Monomorphizer::fn_cache` is deterministic and `Hash`-compatible.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MonoFnKey {
    /// Index into `TypeChecker::fn_sigs` and `typed_bodies`.
    orig_idx: usize,
    /// Sorted concrete type variable bindings.
    type_vars: Vec<(u32, HirType)>,
    /// Sorted concrete const generic bindings.
    const_vars: Vec<(u32, usize)>,
    /// Sorted concrete record row bindings.
    record_rows: Vec<(u32, MonoRecordRow)>,
    /// Sorted concrete variant row bindings.
    variant_rows: Vec<(u32, BTreeMap<String, Vec<HirType>>)>,
}

impl MonoFnKey {
    /// Builds a canonical hashable specialization key from an original function index
    /// and its concrete [`MonoSubst`].
    fn new(orig_idx: usize, subst: &MonoSubst) -> Self {
        Self {
            orig_idx,
            type_vars: subst
                .type_vars
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            const_vars: subst.const_vars.iter().map(|(k, v)| (*k, *v)).collect(),
            record_rows: subst
                .record_rows
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            variant_rows: subst
                .variant_rows
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
        }
    }
}

/// Worklist item representing a queued function specialization whose output slot has
/// already been reserved in `Monomorphizer::out_fns`.
struct PendingMono {
    /// Original function index in `TypeChecker::fn_sigs`.
    orig_idx: usize,
    /// Pre-allocated pre-remap [`FnId`] slot in `out_fns`.
    fn_id: FnId,
    /// Final mangled (or original, for the first specialization) function name.
    name: String,
    /// Concrete substitution environment active while lowering the body.
    subst: MonoSubst,
    /// Specialization call depth used to guard against infinite polymorphic recursion.
    depth: usize,
}

/// Stateful Stage 3 monomorphizer that lowers Stage 2 typed functions, generic nominals,
/// dynamic dispatch vtables, and reflection operations into a concrete [`HirProgram`].
///
/// The type checker reference `tc` is held mutably to report diagnostics, reuse type
/// unification for interface impl selection, and intern reflection metadata descriptors.
pub(crate) struct Monomorphizer<'a, 'b> {
    /// Stage 2 type checker supplying signatures, nominal definitions, unification, and diagnostics.
    tc: &'a mut TypeChecker<'b>,
    /// Typed function bodies indexed identically to `tc.fn_sigs`.
    typed_bodies: Vec<TypedBlock>,
    /// Inferred effect sets per original function index, used as ceilings during specialization.
    inferred_effects: Vec<EffectSet>,
    /// Concrete monomorphized nominal definitions (`HirProgram.type_defs`).
    type_defs: Vec<HirTypeDef>,
    /// Memoization table from `(NominalDefId, type_args, const_args)` to interned [`HirNominalId`].
    nominal_cache: HashMap<(NominalDefId, Vec<HirType>, Vec<usize>), HirNominalId>,
    /// Maps `(orig_fn_idx, mono_key)` -> pre-remap allocated `FnId` and specialized name.
    fn_cache: HashMap<MonoFnKey, (FnId, String)>,
    /// Per original function index, how many specializations have been generated.
    spec_counts: Vec<usize>,
    /// Allocated output function slots (filled as worklist drains or adapters are synthesized).
    out_fns: Vec<Option<HirFunction>>,
    /// Maps each original function index to its generated pre-remap `FnId`s in creation order.
    orig_to_out_ids: Vec<Vec<FnId>>,
    /// Synthesized closure-ABI adapter thunks for first-class named functions (`target_fn -> adapter_fn`).
    fn_value_adapters: HashMap<FnId, FnId>,
    /// Pre-remap `FnId`s of all synthesized adapter thunks (appended after user functions during re-indexing).
    adapter_out_ids: Vec<FnId>,
    /// LIFO worklist of queued [`PendingMono`] specializations awaiting body lowering.
    worklist: Vec<PendingMono>,
    /// Counter for synthetic compiler-generated locals, offset far above source-level local IDs.
    next_synth_local: u32,
    /// Cached vtable adapters for built-in interfaces (`Hashable`, `Display`) keyed by `(interface, receiver_ty)`.
    builtin_adapters: HashMap<(String, HirType), FnId>,
    /// Cached closure-ABI vtable adapters keyed by `(target_fn, concrete_receiver, dyn_object_ty)`.
    dyn_adapters: HashMap<(FnId, HirType, HirType), FnId>,
    /// Number of user `.rodata` constants preceding runtime-reflection metadata descriptors.
    const_count: usize,
    /// Interned reflection metadata descriptor entries appended to `HirProgram.rodata_consts`.
    descriptors: Vec<HirConstEntry>,
    /// Pre-remap `FnId` of the function currently being specialized (source for call-graph `edges`).
    active: FnId,
    /// Original `tc.fn_sigs` index of the function currently being specialized.
    active_idx: usize,
    // Preserve the user call site through nested reflection specializations.
    reflection_origins: HashMap<FnId, Span>,
    /// Specialized call-graph edges `(caller, callee)` recorded for fixed-point effect propagation.
    edges: Vec<(FnId, FnId)>,
}

impl<'a, 'b> Monomorphizer<'a, 'b> {
    /// Runs the full Stage 3 monomorphization pipeline and returns a layout-finalized [`HirProgram`].
    ///
    /// # Arguments
    /// - `tc`: Mutable Stage 2 type checker containing signatures, nominal defs, impls, and diagnostics.
    /// - `typed_bodies`: Typed function bodies aligned 1:1 with `tc.fn_sigs`.
    /// - `inferred_effects`: Baseline inferred effect sets aligned 1:1 with `tc.fn_sigs`.
    /// - `raw_thunks`: Typed bodies and source spans for `testing.expect_exit` thunks.
    ///
    /// # Returns
    /// A concrete [`HirProgram`] with remapped `FnId`s, interned descriptors, and finalized
    /// nominal memory layouts. Errors such as `E_POLY_RECURSION`, `E_EFFECT_IN_PURE_FN`,
    /// `E_EFFECT_CEILING`, `E_INVALID_MAIN_SIG`, and `E_INVALID_MAIN_RETURN` are recorded in
    /// `tc.diags`.
    pub(crate) fn run(
        tc: &'a mut TypeChecker<'b>,
        typed_bodies: Vec<TypedBlock>,
        inferred_effects: Vec<EffectSet>,
        raw_thunks: Vec<(TypedBlock, Span)>,
    ) -> HirProgram {
        let fn_count = tc.fn_sigs.len();
        let mut mono = Self {
            tc,
            typed_bodies,
            inferred_effects,
            type_defs: Vec::new(),
            nominal_cache: HashMap::new(),
            fn_cache: HashMap::new(),
            spec_counts: vec![0; fn_count],
            out_fns: Vec::new(),
            orig_to_out_ids: vec![Vec::new(); fn_count],
            fn_value_adapters: HashMap::new(),
            adapter_out_ids: Vec::new(),
            worklist: Vec::new(),
            // Start synthetic locals well above any source-level local ID to prevent collisions.
            next_synth_local: 100_000,
            builtin_adapters: HashMap::new(),
            dyn_adapters: HashMap::new(),
            const_count: 0,
            descriptors: vec![],
            active: FnId(0),
            active_idx: 0,
            reflection_origins: HashMap::new(),
            edges: vec![],
        };

        // 0. Finalize immortal `.rodata` const entries into `HirConstEntry`s.
        let raw_consts = std::mem::take(&mut mono.tc.rodata_consts);
        mono.const_count = raw_consts.len();
        let empty_subst = MonoSubst::default();
        let mut rodata_consts = Vec::with_capacity(raw_consts.len());
        for (name, ty, value) in raw_consts {
            let hty = mono.finalize_ty(&ty, &empty_subst, Span::dummy(SourceId(0)));
            rodata_consts.push(HirConstEntry {
                name,
                ty: hty,
                val: value,
            });
        }

        // 1. Seed all monomorphic non-closure functions in declaration order so Sprint 1/2
        //    functions keep their exact original `FnId`s and names.
        let root_mod = mono.tc.root_module_id;
        let mut main_fn = None;
        for idx in 0..fn_count {
            let sig = &mono.tc.fn_sigs[idx];
            // Stdlib module functions (and private reflection visitors) are specialized
            // lazily on demand so unused helpers never bloat HIR/IR/codegen.
            let lazy = sig.module_id != root_mod
                && (mono.tc.module_names[sig.module_id.0 as usize].starts_with("std::")
                    || (!sig.is_pub && mono.tc.reflection_modules.contains(&sig.module_id)));
            if !lazy && !sig.is_polymorphic && !sig.is_closure {
                let is_root_main =
                    sig.module_id == root_mod && sig.assoc_type.is_none() && sig.name == "main";
                let fn_id = mono.enqueue_specialization(idx, MonoSubst::default(), 0);
                if is_root_main {
                    main_fn = Some(fn_id);
                }
            }
        }

        // 2. Drain specialization worklist until all reachable generic/row-polymorphic
        //    callees and closures are monomorphized.
        while let Some(task) = mono.worklist.pop() {
            let hir_fn = mono.specialize_function(&task);
            mono.out_fns[task.fn_id.0 as usize] = Some(hir_fn);
        }

        // Propagate the effects of concrete interface selections through the
        // specialized graph, including recursive helpers, before ID remapping.
        loop {
            let mut changed = false;
            for &(src, dst) in &mono.edges {
                let Some(Some(target)) = mono.out_fns.get(dst.0 as usize) else {
                    continue;
                };
                let effects = target.effects.clone();
                if let Some(Some(f)) = mono.out_fns.get_mut(src.0 as usize) {
                    for e in effects {
                        changed |= f.effects.insert(e);
                    }
                }
            }
            if !changed {
                break;
            }
        }
        // Reject any specialization whose propagated effects exceed the pure/ceiling contract
        // inferred for the original function declaration.
        for (idx, ids) in mono.orig_to_out_ids.iter().enumerate() {
            let sig = &mono.tc.fn_sigs[idx];
            for id in ids {
                if let Some(f) = &mono.out_fns[id.0 as usize]
                    && !f.effects.is_subset(&mono.inferred_effects[idx])
                {
                    if !sig.is_effectful {
                        mono.tc.diags.error(
                            "E_EFFECT_IN_PURE_FN",
                            format!("specialization of {} requires effects", sig.name),
                            sig.span,
                        );
                    }
                    if let Some(m) = mono.tc.interfaces.methods.get(&idx)
                        && let Some(tags) = m
                            .contract
                            .effect
                            .as_ref()
                            .and_then(|e| e.explicit_tags.as_ref())
                        && f.effects
                            .iter()
                            .any(|e| !tags.iter().any(|t| t.node == e.as_str()))
                    {
                        mono.tc.diags.error(
                            "E_EFFECT_CEILING",
                            "specialization exceeds interface ceiling",
                            sig.span,
                        );
                    }
                    if sig
                        .effect_ceiling
                        .as_ref()
                        .is_some_and(|c| !f.effects.is_subset(c))
                    {
                        mono.tc.diags.error(
                            "E_EFFECT_CEILING",
                            "specialization exceeds effect ceiling",
                            sig.span,
                        );
                    }
                }
            }
        }
        // 3. Re-order functions cleanly in original declaration order (+ adapters at end),
        //    remapping every `FnId` across calls, closures, and `FnValue`s.
        let mut ordered_old_ids: Vec<usize> = Vec::with_capacity(mono.out_fns.len());
        for ids in &mono.orig_to_out_ids {
            for id in ids {
                ordered_old_ids.push(id.0 as usize);
            }
        }
        for id in &mono.adapter_out_ids {
            ordered_old_ids.push(id.0 as usize);
        }
        let mut old_to_new: HashMap<FnId, FnId> = HashMap::new();
        for (new_idx, &old_idx) in ordered_old_ids.iter().enumerate() {
            old_to_new.insert(FnId(old_idx as u32), FnId(new_idx as u32));
        }

        let mut hir_fns: Vec<HirFunction> = Vec::with_capacity(ordered_old_ids.len());
        for (new_idx, old_idx) in ordered_old_ids.into_iter().enumerate() {
            let mut f = mono.out_fns[old_idx]
                .take()
                .expect("monomorphized function slot must be populated");
            f.id = FnId(new_idx as u32);
            remap_fn_ids_in_block(&mut f.body, &old_to_new);
            hir_fns.push(f);
        }
        if let Some(mf) = main_fn {
            main_fn = old_to_new.get(&mf).copied();
        }

        // 4. Materialize `testing.expect_exit` thunks (they can call polymorphic helpers and closures too!).
        let mut hir_thunks = Vec::with_capacity(raw_thunks.len());
        for (idx, (tbody, tspan)) in raw_thunks.into_iter().enumerate() {
            let prev_adapters = mono.adapter_out_ids.len();
            let first_new_fn = hir_fns.len();
            let mut hbody = mono.specialize_block(&tbody, None, &empty_subst, 0);
            while let Some(task) = mono.worklist.pop() {
                let mut f = mono.specialize_function(&task);
                let new_id = FnId(hir_fns.len() as u32);
                old_to_new.insert(task.fn_id, new_id);
                f.id = new_id;
                hir_fns.push(f);
            }
            for &aid in &mono.adapter_out_ids[prev_adapters..] {
                if let Some(mut f) = mono.out_fns[aid.0 as usize].take() {
                    let new_id = FnId(hir_fns.len() as u32);
                    old_to_new.insert(aid, new_id);
                    f.id = new_id;
                    hir_fns.push(f);
                }
            }
            // Remap all newly materialized functions ONLY after every transitive callee has
            // received its final compacted `FnId` in `old_to_new`.
            for f in &mut hir_fns[first_new_fn..] {
                remap_fn_ids_in_block(&mut f.body, &old_to_new);
            }
            remap_fn_ids_in_block(&mut hbody, &old_to_new);
            let ret_ty = hbody.ty.clone();
            hir_thunks.push(HirFunction {
                foreign: None,
                id: FnId((hir_fns.len() + idx) as u32),
                module: mono.tc.module_names[root_mod.0 as usize].clone(),
                name: format!("__bf_expect_exit_thunk_{idx}"),
                display_name: format!("__bf_expect_exit_thunk_{idx}"),
                is_pub: false,
                is_test: false,
                is_closure: false,
                capture_tys: Vec::new(),
                is_effectful: true,
                effects: EffectSet::new(),
                params: Vec::new(),
                ret_ty,
                body: hbody,
                span: tspan,
            });
        }

        // 5. Validate `main` signature if present.
        if let Some(mf_id) = main_fn {
            let mf = &hir_fns[mf_id.0 as usize];
            if !mf.params.is_empty()
                && !(mf.params.len() == 1
                    && !mf.params[0].is_mut
                    && mf.params[0].ty == HirType::DynArray(Box::new(HirType::Str)))
            {
                mono.tc.diags.error(
                    "E_INVALID_MAIN_SIG",
                    "`main` accepts no parameters or a single `args: Array[Str]`",
                    mf.span,
                );
            }
            let valid_main_ret = matches!(
                mf.ret_ty,
                HirType::Unit
                    | HirType::Never
                    | HirType::Int(IntKind::I32)
                    | HirType::Int(IntKind::I64)
            ) || matches!(
                &mf.ret_ty,
                HirType::Variant(arms)
                    if matches!(arms.get("Ok").map(|v| v.as_slice()), Some([HirType::Unit]))
            );
            if !valid_main_ret {
                mono.tc.diags.error(
                    "E_INVALID_MAIN_RETURN",
                    format!(
                        "`main` must return `Unit`, `i32`, `Int`, or `[#Ok(()) | ..]`, found `{}`",
                        mf.ret_ty
                    ),
                    mf.span,
                );
            }
        }

        // Append metadata descriptors after user `.rodata` constants so earlier
        // `ConstRef` indices computed from `self.const_count` remain valid.
        rodata_consts.extend(mono.descriptors);
        // 6. Finalize hybrid <=32B unboxed vs >32B (or recursive) Perceus-boxed layouts!
        let mut program = HirProgram {
            type_defs: mono.type_defs,
            rodata_consts,
            functions: hir_fns,
            main_fn,
            expect_exit_thunks: hir_thunks,
        };
        bf_hir::finalize_program_layouts(&mut program);
        program
    }

    /// Allocates a fresh synthetic [`LocalId`] guaranteed not to collide with source locals.
    fn alloc_synth_local(&mut self) -> LocalId {
        let id = LocalId(self.next_synth_local);
        self.next_synth_local += 1;
        id
    }

    /// Resolves and evaluates a [`ConstDim`] expression under `subst` to a concrete `usize`.
    ///
    /// Emits `E_CONST_EVAL` (if no prior errors exist) and falls back to `0` on failure.
    fn eval_const_dim(&mut self, dim: &ConstDim, subst: &MonoSubst, span: Span) -> usize {
        let resolved = self.tc.subst.resolve_const_dim_lossy(dim);
        match resolved.eval_concrete(&subst.const_vars) {
            Ok(v) => v,
            Err(msg) => {
                if !self.tc.diags.has_errors() {
                    self.tc.diags.error("E_CONST_EVAL", msg, span);
                }
                0
            }
        }
    }

    /// Reserves or retrieves a pre-remap [`FnId`] for `(orig_idx, subst)` and pushes a
    /// [`PendingMono`] task onto the worklist if not already cached.
    ///
    /// Enforces `MAX_MONO_DEPTH`, `MAX_TYPE_NODES`, and `MAX_TYPE_DEPTH`, emitting
    /// `E_POLY_RECURSION` if exceeded. Reuses the original function name for the first
    /// specialization and appends `$mono{n}` for subsequent ones.
    fn enqueue_specialization(
        &mut self,
        orig_idx: usize,
        subst: MonoSubst,
        depth: usize,
    ) -> FnId {
        let key = MonoFnKey::new(orig_idx, &subst);
        if let Some((existing_id, _)) = self.fn_cache.get(&key) {
            return *existing_id;
        }
        let oversized = subst.type_vars.values().any(|ty| {
            let mut remaining = MAX_TYPE_NODES;
            !within_type_budget(ty, MAX_TYPE_DEPTH, &mut remaining)
        });
        if depth > MAX_MONO_DEPTH || oversized {
            let sig = &self.tc.fn_sigs[orig_idx];
            let limit = if oversized { "type size" } else { "depth" };
            self.tc.diags.error(
                "E_POLY_RECURSION",
                format!(
                    "monomorphization {limit} limit exceeded for `{}` (possible polymorphic recursion)", sig.name
                ),
                sig.span,
            );
            if let Some(&first_id) = self.orig_to_out_ids[orig_idx].first() {
                return first_id;
            }
        }
        let spec_num = self.spec_counts[orig_idx];
        self.spec_counts[orig_idx] += 1;
        let base_name = self.tc.fn_sigs[orig_idx].name.clone();
        let name = if spec_num == 0 {
            base_name
        } else {
            format!("{base_name}$mono{spec_num}")
        };
        let fn_id = FnId(self.out_fns.len() as u32);
        self.out_fns.push(None);
        self.orig_to_out_ids[orig_idx].push(fn_id);
        self.fn_cache.insert(key, (fn_id, name.clone()));
        self.worklist.push(PendingMono {
            orig_idx,
            fn_id,
            name,
            subst,
            depth,
        });
        fn_id
    }

    /// Synthesizes (or reuses) a closure-ABI adapter thunk for a first-class named function
    /// `target_fn_id` so `CallIndirect` always passes `(%env, params...)` cleanly regardless
    /// of `target_fn_id`'s borrow ABI.
    fn get_or_create_fn_value_adapter(
        &mut self,
        target_fn_id: FnId,
        target_name: &str,
        display_name: &str,
        fn_ty: &HirType,
        span: Span,
    ) -> FnId {
        if let Some(&existing) = self.fn_value_adapters.get(&target_fn_id) {
            return existing;
        }
        let (param_tys, ret_ty) = match fn_ty {
            HirType::Fn { params, ret } => (params.clone(), (**ret).clone()),
            _ => (Vec::new(), HirType::Unit),
        };
        let adapter_id = FnId(self.out_fns.len() as u32);
        let mut params = Vec::with_capacity(param_tys.len());
        let mut call_args = Vec::with_capacity(param_tys.len());
        for (i, pty) in param_tys.into_iter().enumerate() {
            let lid = LocalId(i as u32);
            let pname = format!("__p{i}");
            params.push(HirParam {
                id: lid,
                name: pname.clone(),
                is_mut: false,
                ty: pty.clone(),
            });
            call_args.push(HirCallArg {
                expr: HirExpr {
                    kind: HirExprKind::Local(lid, pname),
                    ty: pty,
                    span,
                },
                mut_local: None,
            });
        }
        let call_expr = HirExpr {
            kind: HirExprKind::Call {
                callee: target_fn_id,
                callee_name: target_name.to_string(),
                args: call_args,
            },
            ty: ret_ty.clone(),
            span,
        };
        let adapter_fn = HirFunction {
            foreign: None,
            id: adapter_id,
            module: self.tc.module_names[self.tc.root_module_id.0 as usize].clone(),
            name: format!("__fn_adapter_{}", adapter_id.0),
            display_name: display_name.to_string(),
            is_pub: false,
            is_test: false,
            is_closure: true,
            capture_tys: Vec::new(),
            is_effectful: true,
            effects: EffectSet::new(),
            params,
            ret_ty: ret_ty.clone(),
            body: HirBlock {
                stmts: Vec::new(),
                tail: Some(Box::new(call_expr)),
                ty: ret_ty,
                span,
            },
            span,
        };
        self.out_fns.push(Some(adapter_fn));
        self.adapter_out_ids.push(adapter_id);
        self.fn_value_adapters.insert(target_fn_id, adapter_id);
        adapter_id
    }

    /// Synthesizes (or reuses) a closure-ABI vtable entry forwarding from a `dyn` object
    /// to a concrete interface method specialization.
    ///
    /// Loads the concrete receiver from capture slot `0` and forwards the remaining erased
    /// parameters to the ordinary specialized ABI. Returns `None` if unifying `concrete`
    /// with the method's receiver parameter fails.
    fn dyn_adapter(
        &mut self,
        idx: usize,
        object: &HirType,
        concrete: &HirType,
        depth: usize,
        span: Span,
    ) -> Option<FnId> {
        let (ps, ret, inst) = self.tc.instantiate_fn_scheme(idx, &[], span);
        let recv = self.from_hir(concrete);
        if self.tc.unify_types(&recv, &ps.first()?.1, span).is_err() {
            return None;
        }
        let sub = inst
            .as_ref()
            .map(|i| self.build_callee_subst(i, &MonoSubst::default(), span))
            .unwrap_or_default();
        let target = self.enqueue_specialization(idx, sub, depth + 1);
        let key = (target, concrete.clone(), object.clone());
        if let Some(id) = self.dyn_adapters.get(&key) {
            return Some(*id);
        }
        let id = FnId(self.out_fns.len() as u32);
        let mut args = vec![HirCallArg {
            expr: HirExpr {
                kind: HirExprKind::LoadCapture { index: 0 },
                ty: concrete.clone(),
                span,
            },
            mut_local: None,
        }];
        let mut params = vec![];
        for (i, (_, t)) in ps.iter().skip(1).enumerate() {
            let ty = self.finalize_ty(t, &MonoSubst::default(), span);
            let name = format!("arg{i}");
            let local = LocalId(i as u32);
            params.push(HirParam {
                id: local,
                name: name.clone(),
                is_mut: false,
                ty: ty.clone(),
            });
            args.push(HirCallArg {
                expr: HirExpr {
                    kind: HirExprKind::Local(local, name),
                    ty,
                    span,
                },
                mut_local: None,
            });
        }
        let ty = self.finalize_ty(&ret, &MonoSubst::default(), span);
        let sig = &self.tc.fn_sigs[idx];
        let expr = HirExpr {
            kind: HirExprKind::Call {
                callee: target,
                callee_name: sig.name.clone(),
                args,
            },
            ty: ty.clone(),
            span,
        };
        self.out_fns.push(Some(HirFunction {
            foreign: None,
            id,
            module: self.tc.module_names[sig.module_id.0 as usize].clone(),
            name: format!("__dyn_{}", id.0),
            display_name: sig.name.clone(),
            is_pub: false,
            is_test: false,
            is_closure: true,
            capture_tys: vec![concrete.clone()],
            is_effectful: sig.is_effectful,
            effects: self.inferred_effects[idx].clone(),
            params,
            ret_ty: ty.clone(),
            body: HirBlock {
                stmts: vec![],
                tail: Some(Box::new(expr)),
                ty,
                span,
            },
            span,
        }));
        self.adapter_out_ids.push(id);
        self.dyn_adapters.insert(key, id);
        Some(id)
    }

    /// Completes a mutable `dyn` adapter after all sibling method IDs in the vtable are known.
    ///
    /// Rewrites the adapter body to copy capture `0` into a mutable local, pass it via
    /// `mut_local`, and return `(method result, updated object)`. Reboxing a new closure
    /// environment preserves all outstanding snapshots of the old receiver.
    ///
    /// No-ops if `adapter` is missing or has already been rewritten (non-empty `body.stmts`).
    fn finish_mut_adapter(&mut self, adapter: FnId, object: &HirType, meta: usize, table: &[FnId]) {
        let Some(f) = &mut self.out_fns[adapter.0 as usize] else {
            return;
        };
        if !f.body.stmts.is_empty() {
            return;
        }
        let span = f.span;
        let concrete = f.capture_tys[0].clone();
        let receiver = LocalId(f.params.len() as u32);
        let mut call = f.body.tail.take().unwrap();
        let HirExprKind::Call { args, .. } = &mut call.kind else {
            unreachable!()
        };
        let local = HirExpr {
            kind: HirExprKind::Local(receiver, "self".into()),
            ty: concrete.clone(),
            span,
        };
        let value = std::mem::replace(&mut args[0].expr, local.clone());
        args[0].mut_local = Some(receiver);
        f.body.stmts.push(HirStmt::Let {
            id: receiver,
            name: "self".into(),
            is_mut: true,
            ty: concrete,
            value,
            span,
        });
        let updated = HirExpr {
            kind: HirExprKind::MakeClosure {
                fn_id: table[0],
                captures: vec![local],
                vtable: Some((meta, table.to_vec())),
            },
            ty: object.clone(),
            span,
        };
        f.ret_ty = HirType::Tuple(vec![call.ty.clone(), object.clone()]);
        f.body.ty = f.ret_ty.clone();
        f.body.tail = Some(Box::new(HirExpr {
            kind: HirExprKind::MakeTuple(vec![*call, updated]),
            ty: f.ret_ty.clone(),
            span,
        }));
    }

    /// Synthesizes (or reuses) a closure-ABI vtable adapter for built-in interfaces
    /// (`Hashable` -> `HirExprKind::Hash`, `Display` -> `HirExprKind::ToStr`).
    ///
    /// Returns `None` for any interface name other than `"Hashable"` or `"Display"`.
    fn builtin_adapter(&mut self, name: &str, concrete: &HirType, span: Span) -> Option<FnId> {
        let key = (name.to_string(), concrete.clone());
        if let Some(id) = self.builtin_adapters.get(&key) {
            return Some(*id);
        }
        let receiver = Box::new(HirExpr {
            kind: HirExprKind::LoadCapture { index: 0 },
            ty: concrete.clone(),
            span,
        });
        let (kind, ty) = match name {
            "Hashable" => (HirExprKind::Hash(receiver), HirType::Int(IntKind::U64)),
            "Display" => (HirExprKind::ToStr(receiver), HirType::Str),
            _ => return None,
        };
        let id = FnId(self.out_fns.len() as u32);
        let expr = HirExpr {
            kind,
            ty: ty.clone(),
            span,
        };
        self.out_fns.push(Some(HirFunction {
            foreign: None,
            id,
            module: "std".into(),
            name: format!("__dyn_{}", id.0),
            display_name: name.to_string(),
            is_pub: false,
            is_test: false,
            is_closure: true,
            capture_tys: vec![concrete.clone()],
            is_effectful: false,
            effects: EffectSet::new(),
            params: vec![],
            ret_ty: ty.clone(),
            body: HirBlock {
                stmts: vec![],
                tail: Some(Box::new(expr)),
                ty,
                span,
            },
            span,
        }));
        self.adapter_out_ids.push(id);
        self.builtin_adapters.insert(key, id);
        Some(id)
    }

    /// Interns a runtime type metadata descriptor for `ty` in `self.descriptors` and
    /// returns its global `.rodata` constant index (offset past user constants).
    fn descriptor(&mut self, ty: &HirType, span: Span) -> usize {
        let concrete = self.from_hir(ty);
        let canonical = self
            .tc
            .subst
            .format_ty_with_defs(&concrete, &self.tc.nominal_defs);
        let desc = self.tc.describe(&concrete, &canonical);
        if let Some(id) = self.tc.metadata.get(&desc) {
            return *id;
        }
        let id = self.const_count + self.descriptors.len();
        let meta = self.finalize_ty(&crate::meta::meta_ty(), &MonoSubst::default(), span);
        self.descriptors.push(HirConstEntry {
            name: format!("$meta{id}"),
            ty: meta,
            val: desc.value(),
        });
        self.tc.metadata.insert(desc, id);
        id
    }

    /// Reconstructs a Stage 2 [`Ty`] from a concrete [`HirType`] so Stage 2 interface
    /// selection, unification, and metadata description can operate on specialized types.
    fn from_hir(&self, h: &HirType) -> Ty {
        let rec = |t: &HirType| Box::new(self.from_hir(t));
        match h {
            HirType::Nominal(n) => {
                if let Some(((id, args, cs), _)) =
                    self.nominal_cache.iter().find(|(_, id)| **id == n.id)
                {
                    Ty::Nominal {
                        def_id: *id,
                        args: args.iter().map(|t| self.from_hir(t)).collect(),
                        const_args: cs.iter().copied().map(ConstDim::Concrete).collect(),
                    }
                } else {
                    Ty::Concrete(h.clone())
                }
            }
            HirType::Variant(arms) => Ty::Variant {
                arms: arms
                    .iter()
                    .map(|(tag, ts)| (tag.clone(), ts.iter().map(|t| self.from_hir(t)).collect()))
                    .collect(),
                open_var: None,
            },
            HirType::Record(fs) => Ty::Record {
                fields: fs
                    .iter()
                    .map(|(n, t)| {
                        (
                            n.clone(),
                            crate::RecordFieldTy {
                                ty: self.from_hir(t),
                                optional: false,
                            },
                        )
                    })
                    .collect(),
                tail: None,
            },
            HirType::Nullable(t) => Ty::Nullable(rec(t)),
            HirType::DynArray(t) => Ty::DynArray(rec(t)),
            HirType::Handle(k, a, b) => Ty::Handle(*k, rec(a), rec(b)),
            HirType::Weak(t) => Ty::Weak(rec(t)),
            HirType::RawVal(t) => Ty::RawVal(rec(t)),
            HirType::Array(t, n) => Ty::Array(rec(t), ConstDim::Concrete(*n)),
            HirType::Tuple(ts) => Ty::Tuple(ts.iter().map(|t| self.from_hir(t)).collect()),
            _ => Ty::Concrete(h.clone()),
        }
    }

    /// Attempts to dispatch a unary built-in interface (`Display::to_str`, `Hashable::hash`)
    /// to an explicit user/stdlib `impl`, returning `Err(arg)` to fall back to runtime `TypeOps`.
    fn try_call_unary_interface(
        &mut self,
        interface: &str,
        method: &str,
        arg: HirExpr,
        ret_ty: HirType,
        subst: &MonoSubst,
        depth: usize,
        span: Span,
    ) -> Result<HirExpr, HirExpr> {
        let tuple = [self.from_hir(&arg.ty)];
        let selected = self.tc.select_impl(interface, &tuple, span).and_then(|id| {
            self.tc
                .interfaces
                .methods
                .iter()
                .find(|(_, m)| m.head == id && m.name == method)
                .map(|(&idx, _)| idx)
        });
        let Some(idx) = selected else {
            return Err(arg);
        };
        if idx == self.active_idx {
            return Err(arg);
        }
        let (ps, ret, inst) = self.tc.instantiate_fn_scheme(idx, &[], span);
        if let Some((_, p)) = ps.first() {
            let t = self.from_hir(&arg.ty);
            let _ = self.tc.unify_types(&t, p, span);
        }
        let out = self.from_hir(&ret_ty);
        let _ = self.tc.unify_types(&ret, &out, span);
        let sub = inst
            .as_ref()
            .map(|i| self.build_callee_subst(i, subst, span))
            .unwrap_or_default();
        let callee = self.enqueue_specialization(idx, sub, depth + 1);
        self.edges.push((self.active, callee));
        Ok(HirExpr {
            kind: HirExprKind::Call {
                callee,
                callee_name: method.to_string(),
                args: vec![HirCallArg {
                    expr: arg,
                    mut_local: None,
                }],
            },
            ty: ret_ty,
            span,
        })
    }

    /// Lowers a single queued [`PendingMono`] function task into a concrete [`HirFunction`].
    ///
    /// Checks interface bounds and deferred const equations under `task.subst` (emitting
    /// `E_UNSATISFIED_BOUND` or `E_TYPE_MISMATCH` on failure), finalizes parameter, capture,
    /// and return types, specializes the body, and marks parameterless root-module `test_*`
    /// functions for test discovery.
    fn specialize_function(&mut self, task: &PendingMono) -> HirFunction {
        self.active = task.fn_id;
        self.active_idx = task.orig_idx;
        self.tc.cur_module_id = self.tc.fn_sigs[task.orig_idx].module_id;
        if let Some(bounds) = self.tc.interfaces.bounds.get(&task.orig_idx).cloned() {
            for (t, key, args) in bounds {
                let span = self.tc.fn_sigs[task.orig_idx].span;
                let tuple: Vec<_> = std::iter::once(&t)
                    .chain(&args)
                    .map(|t| {
                        let h = self.finalize_ty(t, &task.subst, span);
                        self.from_hir(&h)
                    })
                    .collect();
                if self.tc.select_impl(&key, &tuple, span).is_none()
                    && !self.tc.builtin_bound(&key, &tuple)
                {
                    self.tc.diags.error(
                        "E_UNSATISFIED_BOUND",
                        format!("missing implementation of {key}"),
                        span,
                    );
                }
            }
        }
        let sig = self.tc.fn_sigs[task.orig_idx].clone();
        // Verify any deferred const equations under this specialization's `const_vars`.
        let deferred = self.tc.subst.deferred_const_eqs.clone();
        for (lhs, rhs, eq_span) in &deferred {
            let l_res = self.tc.subst.resolve_const_dim_lossy(lhs);
            let r_res = self.tc.subst.resolve_const_dim_lossy(rhs);
            if let (Ok(lv), Ok(rv)) = (
                l_res.eval_concrete(&task.subst.const_vars),
                r_res.eval_concrete(&task.subst.const_vars),
            ) && lv != rv
            {
                self.tc.diags.error(
                    "E_TYPE_MISMATCH",
                    format!("const generic dimension mismatch: `{lv}` != `{rv}`"),
                    *eq_span,
                );
            }
        }

        let mut hir_params = Vec::with_capacity(sig.params.len());
        for (id, name, is_mut, ty) in &sig.params {
            let concrete = self.finalize_ty(ty, &task.subst, sig.span);
            hir_params.push(HirParam {
                id: *id,
                name: name.clone(),
                is_mut: *is_mut,
                ty: concrete,
            });
        }
        let capture_tys: Vec<HirType> = sig
            .capture_tys
            .iter()
            .map(|ct| self.finalize_ty(ct, &task.subst, sig.span))
            .collect();
        let ret_ty = self.finalize_ty(&sig.ret_ty, &task.subst, sig.span);
        let body_clone = self.typed_bodies[task.orig_idx].clone();
        let hir_body = self.specialize_block(&body_clone, Some(&ret_ty), &task.subst, task.depth);

        let is_test = sig.module_id == self.tc.root_module_id
            && !sig.is_closure
            && sig.assoc_type.is_none()
            && sig.name.starts_with("test_")
            && hir_params.is_empty();

        HirFunction {
            foreign: self.tc.foreign(task.orig_idx),
            id: task.fn_id,
            module: self.tc.module_names[sig.module_id.0 as usize].clone(),
            name: task.name.clone(),
            display_name: sig.display_name.clone(),
            is_pub: sig.is_pub,
            is_test,
            is_closure: sig.is_closure,
            capture_tys,
            is_effectful: sig.is_effectful,
            effects: self.inferred_effects[task.orig_idx].clone(),
            params: hir_params,
            ret_ty,
            body: hir_body,
            span: sig.span,
        }
    }

    /// Interns a concrete nominal type instantiation `(def_id, concrete_args, concrete_const_args)`
    /// into `self.type_defs` and returns its [`HirNominalRef`].
    ///
    /// Inserts a placeholder [`HirTypeDef`] and caches its [`HirNominalId`] *before* recursing
    /// into fields or ADT arms so recursive nominal types (`List[T]`, `TreeNode[T]`) terminate
    /// cleanly in O(1). Layout fields are populated later by [`bf_hir::finalize_program_layouts`].
    fn intern_nominal(
        &mut self,
        def_id: NominalDefId,
        concrete_args: Vec<HirType>,
        concrete_const_args: Vec<usize>,
        span: Span,
    ) -> HirNominalRef {
        let key = (def_id, concrete_args.clone(), concrete_const_args.clone());
        if let Some(&existing_id) = self.nominal_cache.get(&key) {
            return self.type_defs[existing_id.0 as usize].as_ref();
        }

        let new_id = HirNominalId(self.type_defs.len() as u32);
        self.nominal_cache.insert(key, new_id);

        let def = self.tc.nominal_defs[def_id.0 as usize].clone();
        let full_name = if concrete_args.is_empty() && concrete_const_args.is_empty() {
            def.name.clone()
        } else {
            let mut parts = Vec::new();
            let mut ti = 0usize;
            let mut ci = 0usize;
            for gp in &def.explicit_params {
                match gp {
                    GenericParamSpec::Type { .. } => {
                        if let Some(a) = concrete_args.get(ti) {
                            parts.push(a.to_string());
                        }
                        ti += 1;
                    }
                    GenericParamSpec::Const { .. } => {
                        if let Some(c) = concrete_const_args.get(ci) {
                            parts.push(c.to_string());
                        }
                        ci += 1;
                    }
                    _ => {}
                }
            }
            if parts.is_empty() {
                for a in &concrete_args {
                    parts.push(a.to_string());
                }
                for c in &concrete_const_args {
                    parts.push(c.to_string());
                }
            }
            format!("{}[{}]", def.name, parts.join(", "))
        };
        let module_name = self.tc.module_names[def.module_id.0 as usize].clone();

        // Push placeholder slot first (tie-the-knot for recursive nominal definitions).
        self.type_defs.push(HirTypeDef {
            repr_c: self.tc.repr_c(def_id),
            id: new_id,
            module: module_name,
            name: full_name,
            is_opaque: def.is_opaque,
            is_recursive: false,
            is_boxed: false,
            has_rc: false,
            uses_null_niche: false,
            size: 8,
            align: 8,
            alloc_size: 0,
            payload_offset: 0,
            kind: HirTypeDefKind::Newtype {
                inner: HirType::Unit,
            },
        });

        let mut nom_subst = MonoSubst::default();
        for (p_var, c_arg) in def.type_param_vars.iter().zip(concrete_args.iter()) {
            nom_subst.type_vars.insert(*p_var, c_arg.clone());
        }
        for (c_var, c_val) in def.const_param_vars.iter().zip(concrete_const_args.iter()) {
            nom_subst.const_vars.insert(*c_var, *c_val);
        }

        let kind = match &def.body {
            NominalBodyKind::Record(fields) => {
                let mut hfields = Vec::with_capacity(fields.len());
                for (fname, rf) in fields {
                    let mut fty = self.finalize_ty(&rf.ty, &nom_subst, span);
                    if rf.optional {
                        fty = HirType::nullable(fty);
                    }
                    hfields.push(HirRecordField {
                        name: fname.clone(),
                        ty: fty,
                        offset: 0,
                    });
                }
                HirTypeDefKind::Record { fields: hfields }
            }
            NominalBodyKind::Adt(arms) => {
                let mut harms = BTreeMap::new();
                for (tag, ps) in arms {
                    let hps: Vec<HirType> = ps
                        .iter()
                        .map(|p| self.finalize_ty(p, &nom_subst, span))
                        .collect();
                    harms.insert(tag.clone(), hps);
                }
                HirTypeDefKind::Adt { arms: harms }
            }
            NominalBodyKind::Newtype(inner) => {
                let hinner = self.finalize_ty(inner, &nom_subst, span);
                HirTypeDefKind::Newtype { inner: hinner }
            }
        };

        self.type_defs[new_id.0 as usize].kind = kind;
        self.type_defs[new_id.0 as usize].as_ref()
    }

    /// Resolves a record row variable ID under `subst` into a concrete [`MonoRecordRow`].
    ///
    /// Preserves a `Nominal` representation when all bound fields already exist on the
    /// underlying nominal record; otherwise flattens both into structural `Fields`.
    fn resolve_mono_record_row(
        &mut self,
        row_id: u32,
        subst: &MonoSubst,
        span: Span,
    ) -> MonoRecordRow {
        let root = self.tc.subst.find_record_row(row_id);
        if let Some(bound) = subst.record_rows.get(&root) {
            return bound.clone();
        }
        match self.tc.subst.record_rows.get(&root).cloned() {
            Some(RecordRowState::Nominal {
                def_id,
                args,
                const_args,
                ..
            }) => {
                let c_args: Vec<HirType> = args
                    .iter()
                    .map(|a| self.finalize_ty(a, subst, span))
                    .collect();
                let c_cargs: Vec<usize> = const_args
                    .iter()
                    .map(|c| self.eval_const_dim(c, subst, span))
                    .collect();
                MonoRecordRow::Nominal(self.intern_nominal(def_id, c_args, c_cargs, span))
            }
            Some(RecordRowState::Bound { fields, tail }) => {
                let mut merged = BTreeMap::new();
                for (k, rf) in fields {
                    let mut ft = self.finalize_ty(&rf.ty, subst, span);
                    if rf.optional {
                        ft = HirType::nullable(ft);
                    }
                    merged.insert(k, ft);
                }
                if let Some(t) = tail {
                    match self.resolve_mono_record_row(t, subst, span) {
                        MonoRecordRow::Nominal(nref) => {
                            let nom_fields = self.concrete_record_fields(&HirType::Nominal(nref));
                            let nom_names: HashSet<&str> =
                                nom_fields.iter().map(|(n, _)| n.as_str()).collect();
                            if merged.keys().all(|k| nom_names.contains(k.as_str())) {
                                return MonoRecordRow::Nominal(nref);
                            }
                            for (k, v) in nom_fields {
                                merged.entry(k).or_insert(v);
                            }
                        }
                        MonoRecordRow::Fields(more) => {
                            for (k, v) in more {
                                merged.entry(k).or_insert(v);
                            }
                        }
                    }
                }
                MonoRecordRow::Fields(merged)
            }
            Some(RecordRowState::Open { .. }) | Some(RecordRowState::Link(_)) | None => {
                MonoRecordRow::Fields(BTreeMap::new())
            }
        }
    }

    /// Resolves an open variant row variable ID under `subst`, recursively honoring
    /// match-narrowing links that exclude previously handled tags.
    fn resolve_mono_variant_row(
        &mut self,
        vrow_id: u32,
        subst: &MonoSubst,
        span: Span,
    ) -> BTreeMap<String, Vec<HirType>> {
        let root = self.tc.subst.find_variant_row(vrow_id);
        if let Some(bound) = subst.variant_rows.get(&root) {
            return bound.clone();
        }
        // Narrowing links represent residual rows after match arms have subtracted tags
        // from a parent variant row; resolve the parent first, then drop excluded tags.
        if let Some((parent_id, excluded)) = self.tc.subst.variant_narrow_links.get(&root).cloned() {
            let mut parent_arms = self.resolve_mono_variant_row(parent_id, subst, span);
            for ex in &excluded {
                parent_arms.remove(ex);
            }
            if let Some(VariantRowState::Open { arms, .. } | VariantRowState::Closed(arms)) =
                self.tc.subst.variant_rows.get(&root).cloned()
            {
                for (tag, ps) in arms {
                    if !excluded.contains(&tag) {
                        let cps: Vec<HirType> =
                            ps.iter().map(|p| self.finalize_ty(p, subst, span)).collect();
                        parent_arms.entry(tag).or_insert(cps);
                    }
                }
            }
            return parent_arms;
        }
        match self.tc.subst.variant_rows.get(&root).cloned() {
            Some(VariantRowState::Open { arms, .. } | VariantRowState::Closed(arms)) => arms
                .into_iter()
                .map(|(tag, ps)| {
                    let cps = ps
                        .iter()
                        .map(|p| self.finalize_ty(p, subst, span))
                        .collect();
                    (tag, cps)
                })
                .collect(),
            _ => BTreeMap::new(),
        }
    }

    /// Finalizes a Stage 2 [`Ty`] into a concrete Stage 3 [`HirType`] under `subst`.
    ///
    /// Defaults unconstrained numeric literals to `i64`/`f64`, validates concrete `Weak`
    /// targets (`E_WEAK_TARGET`), interns generic nominals, and reports `E_AMBIGUOUS_TYPE`
    /// if an unbound type variable remains (falling back to `i64`).
    fn finalize_ty(&mut self, ty: &Ty, subst: &MonoSubst, span: Span) -> HirType {
        match self.tc.subst.resolve(ty) {
            Ty::Concrete(h) => h,
            Ty::Var(id) => {
                if let Some(h) = subst.type_vars.get(&id) {
                    h.clone()
                } else {
                    if !self.tc.diags.has_errors() {
                        self.tc.diags.error(
                            "E_AMBIGUOUS_TYPE",
                            format!("could not infer concrete type for ?T{id}"),
                            span,
                        );
                    }
                    HirType::Int(IntKind::I64)
                }
            }
            Ty::IntLit(_) => HirType::Int(IntKind::I64),
            Ty::FloatLit(_) => HirType::Float(FloatKind::F64),
            Ty::DynArray(inner) => {
                HirType::DynArray(Box::new(self.finalize_ty(&inner, subst, span)))
            }
            Ty::Handle(k, a, b) => HirType::Handle(
                k,
                Box::new(self.finalize_ty(&a, subst, span)),
                Box::new(self.finalize_ty(&b, subst, span)),
            ),
            Ty::Weak(inner) => {
                let target = self.finalize_ty(&inner, subst, span);
                // An unconstrained parameter may only become concrete at this call site.
                if !matches!(
                    target,
                    HirType::Handle(HandleKind::Thread, ..)
                        | HirType::Str
                        | HirType::RawVal(_)
                        | HirType::DynArray(_)
                        | HirType::Dyn(_)
                ) {
                    self.tc.diags.error(
                        "E_WEAK_TARGET",
                        format!("Weak requires a non-null heap target, found {target}"),
                        span,
                    );
                }
                HirType::Weak(Box::new(target))
            }
            Ty::RawVal(inner) => HirType::RawVal(Box::new(self.finalize_ty(&inner, subst, span))),
            Ty::Nullable(inner) => HirType::nullable(self.finalize_ty(&inner, subst, span)),
            Ty::Range(kind, elem) => {
                let c_elem = elem.map(|e| Box::new(self.finalize_ty(&e, subst, span)));
                HirType::Range(kind, c_elem)
            }
            Ty::CheckedOverflow(inner) => {
                HirType::CheckedOverflow(Box::new(self.finalize_ty(&inner, subst, span)))
            }
            Ty::Tuple(elems) => HirType::Tuple(
                elems
                    .iter()
                    .map(|e| self.finalize_ty(e, subst, span))
                    .collect(),
            ),
            Ty::Array(elem, dim) => {
                let n = self.eval_const_dim(&dim, subst, span);
                HirType::Array(Box::new(self.finalize_ty(&elem, subst, span)), n)
            }
            Ty::Nominal {
                def_id,
                args,
                const_args,
            } => {
                let c_args: Vec<HirType> = args
                    .iter()
                    .map(|a| self.finalize_ty(a, subst, span))
                    .collect();
                let c_cargs: Vec<usize> = const_args
                    .iter()
                    .map(|c| self.eval_const_dim(c, subst, span))
                    .collect();
                HirType::Nominal(self.intern_nominal(def_id, c_args, c_cargs, span))
            }
            Ty::Fn { params, ret, .. } => HirType::Fn {
                params: params
                    .iter()
                    .map(|p| self.finalize_ty(p, subst, span))
                    .collect(),
                ret: Box::new(self.finalize_ty(&ret, subst, span)),
            },
            Ty::Record { fields, tail } => {
                if let Some(rid) = tail {
                    match self.resolve_mono_record_row(rid, subst, span) {
                        MonoRecordRow::Nominal(nref) => {
                            let nom_fields = self.concrete_record_fields(&HirType::Nominal(nref));
                            let nom_names: HashSet<&str> =
                                nom_fields.iter().map(|(n, _)| n.as_str()).collect();
                            let extends_with_new_field = fields
                                .iter()
                                .any(|(k, rf)| !rf.optional && !nom_names.contains(k.as_str()));
                            if !extends_with_new_field {
                                return HirType::Nominal(nref);
                            }
                            let mut out = BTreeMap::new();
                            for (k, rf) in &fields {
                                if rf.optional {
                                    if let Some((_, ft)) = nom_fields.iter().find(|(n, _)| n == k) {
                                        out.insert(k.clone(), ft.clone());
                                    }
                                } else {
                                    out.insert(k.clone(), self.finalize_ty(&rf.ty, subst, span));
                                }
                            }
                            for (k, v) in nom_fields {
                                out.entry(k).or_insert(v);
                            }
                            return HirType::Record(out);
                        }
                        MonoRecordRow::Fields(concrete_tail) => {
                            let mut out = BTreeMap::new();
                            for (k, rf) in &fields {
                                if rf.optional {
                                    if let Some(tail_ty) = concrete_tail.get(k) {
                                        out.insert(k.clone(), tail_ty.clone());
                                    }
                                } else {
                                    let ft = self.finalize_ty(&rf.ty, subst, span);
                                    out.insert(k.clone(), ft);
                                }
                            }
                            for (k, v) in concrete_tail {
                                out.entry(k).or_insert(v);
                            }
                            return HirType::Record(out);
                        }
                    }
                }
                let mut concrete_fields = BTreeMap::new();
                for (k, rf) in fields {
                    let mut ft = self.finalize_ty(&rf.ty, subst, span);
                    if rf.optional {
                        ft = HirType::nullable(ft);
                    }
                    concrete_fields.insert(k, ft);
                }
                HirType::Record(concrete_fields)
            }
            Ty::Variant { arms, open_var } => {
                let mut concrete_arms = BTreeMap::new();
                if let Some(oid) = open_var {
                    concrete_arms = self.resolve_mono_variant_row(oid, subst, span);
                }
                for (tag, ps) in arms {
                    let cps: Vec<HirType> = ps
                        .iter()
                        .map(|p| self.finalize_ty(p, subst, span))
                        .collect();
                    concrete_arms.entry(tag).or_insert(cps);
                }
                HirType::Variant(concrete_arms)
            }
        }
    }

    /// Looks up a field name on a concrete `HirType` (structural `Record` or `Nominal` record),
    /// returning `Some((field_index, concrete_field_ty))` or `None` if absent.
    fn lookup_concrete_field(&self, container: &HirType, field: &str) -> Option<(usize, HirType)> {
        match container {
            HirType::Record(fields) => fields
                .iter()
                .enumerate()
                .find(|(_, (k, _))| k.as_str() == field)
                .map(|(idx, (_, v))| (idx, v.clone())),
            HirType::Nominal(nref) => match &self.type_defs[nref.id.0 as usize].kind {
                HirTypeDefKind::Record { fields } => fields
                    .iter()
                    .enumerate()
                    .find(|(_, f)| f.name == field)
                    .map(|(idx, f)| (idx, f.ty.clone())),
                _ => None,
            },
            _ => None,
        }
    }

    /// Returns all concrete fields of a concrete record or nominal record in canonical layout order.
    fn concrete_record_fields(&self, container: &HirType) -> Vec<(String, HirType)> {
        match container {
            HirType::Record(fields) => fields
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            HirType::Nominal(nref) => match &self.type_defs[nref.id.0 as usize].kind {
                HirTypeDefKind::Record { fields } => fields
                    .iter()
                    .map(|f| (f.name.clone(), f.ty.clone()))
                    .collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Specializes a [`TypedBlock`] into an [`HirBlock`], forwarding `expected` to the tail
    /// expression and preserving `Never` when a block without a tail diverges.
    fn specialize_block(
        &mut self,
        block: &TypedBlock,
        expected: Option<&HirType>,
        subst: &MonoSubst,
        depth: usize,
    ) -> HirBlock {
        let mut stmts = Vec::with_capacity(block.stmts.len());
        for s in &block.stmts {
            stmts.push(self.specialize_stmt(s, subst, depth));
        }
        let tail = block
            .tail
            .as_deref()
            .map(|t| Box::new(self.specialize_expr(t, expected, subst, depth)));
        let ty = if let Some(t) = &tail {
            t.ty.clone()
        } else {
            let bty = self.finalize_ty(&block.ty, subst, block.span);
            if bty == HirType::Never {
                HirType::Never
            } else {
                HirType::Unit
            }
        };
        HirBlock {
            stmts,
            tail,
            ty,
            span: block.span,
        }
    }

    /// Specializes a [`TypedPattern`] against the concrete scrutinee type `scrut_ty`.
    ///
    /// Resolves signed/unsigned integer literal signs, unwraps nominal/variant payloads,
    /// and represents absent optional record fields with field index `None` so downstream
    /// pattern compilation matches them against `null`.
    fn specialize_pattern(
        &mut self,
        pat: &TypedPattern,
        scrut_ty: &HirType,
        subst: &MonoSubst,
    ) -> HirPattern {
        let pty = scrut_ty.clone();
        let kind = match &pat.kind {
            TypedPatternKind::Wildcard => HirPatternKind::Wildcard,
            TypedPatternKind::Binding {
                id,
                name,
                is_mut,
                narrow_to,
            } => {
                let narrowed = narrow_to
                    .as_ref()
                    .map(|nt| self.finalize_ty(nt, subst, pat.span));
                HirPatternKind::Binding {
                    id: *id,
                    name: name.clone(),
                    is_mut: *is_mut,
                    narrow_to: narrowed,
                }
            }
            TypedPatternKind::IntLit { neg, val } => {
                if let HirType::Int(k) = pty {
                    if k.is_signed() {
                        let signed_val = if *neg {
                            // Avoid overflow when negating `|i128::MIN|`.
                            if *val == (i128::MAX as u128) + 1 {
                                i128::MIN
                            } else {
                                -(*val as i128)
                            }
                        } else {
                            *val as i128
                        };
                        HirPatternKind::IntLit(signed_val)
                    } else {
                        HirPatternKind::UintLit(*val)
                    }
                } else {
                    HirPatternKind::IntLit(*val as i128)
                }
            }
            TypedPatternKind::FloatLit(v) => HirPatternKind::FloatLit(*v),
            TypedPatternKind::BoolLit(b) => HirPatternKind::BoolLit(*b),
            TypedPatternKind::CharLit(c) => HirPatternKind::CharLit(*c),
            TypedPatternKind::StrLit(s) => HirPatternKind::StrLit(s.clone()),
            TypedPatternKind::NullLit => HirPatternKind::NullLit,
            TypedPatternKind::UnitLit => HirPatternKind::UnitLit,
            TypedPatternKind::Some(inner) => {
                let inner_ty = match &pty {
                    HirType::Nullable(i) => (**i).clone(),
                    other => other.clone(),
                };
                HirPatternKind::Some(Box::new(self.specialize_pattern(inner, &inner_ty, subst)))
            }
            TypedPatternKind::Tag { tag, args } => {
                let arg_tys: Vec<HirType> = match &pty {
                    HirType::Variant(arms) => arms.get(tag).cloned().unwrap_or_default(),
                    HirType::CheckedOverflow(ok_ty) if tag == "Ok" => vec![(**ok_ty).clone()],
                    _ => Vec::new(),
                };
                let hargs = args
                    .iter()
                    .enumerate()
                    .map(|(i, a)| {
                        let aty = arg_tys
                            .get(i)
                            .cloned()
                            .unwrap_or_else(|| self.finalize_ty(&a.ty, subst, a.span));
                        self.specialize_pattern(a, &aty, subst)
                    })
                    .collect();
                HirPatternKind::Tag {
                    tag: tag.clone(),
                    args: hargs,
                }
            }
            TypedPatternKind::NominalWrap(inner) => {
                let inner_ty = match &pty {
                    HirType::Nominal(nref) => match &self.type_defs[nref.id.0 as usize].kind {
                        HirTypeDefKind::Newtype { inner } => inner.clone(),
                        HirTypeDefKind::Adt { arms } => HirType::Variant(arms.clone()),
                        _ => self.finalize_ty(&inner.ty, subst, inner.span),
                    },
                    _ => self.finalize_ty(&inner.ty, subst, inner.span),
                };
                HirPatternKind::NominalWrap(Box::new(
                    self.specialize_pattern(inner, &inner_ty, subst),
                ))
            }
            TypedPatternKind::Record { fields } => {
                let mut hfields = Vec::with_capacity(fields.len());
                for (fname, fpat) in fields {
                    if let Some((idx, c_fty)) = self.lookup_concrete_field(&pty, fname) {
                        let pat_target = self.finalize_ty(&fpat.ty, subst, fpat.span);
                        // If concrete field is `Int` and pattern expects `Int?` (optional field
                        // matched against a record with required non-null field), match inner or keep consistent:
                        let eff_ty = if matches!(&pat_target, HirType::Nullable(_))
                            && !matches!(&c_fty, HirType::Nullable(_))
                        {
                            pat_target
                        } else {
                            c_fty
                        };
                        let hp = self.specialize_pattern(fpat, &eff_ty, subst);
                        hfields.push((Some(idx), fname.clone(), hp));
                    } else {
                        // Absent optional field in monomorphized record: lowers to matching against `null`!
                        let pat_ty = self.finalize_ty(&fpat.ty, subst, fpat.span);
                        let hp = self.specialize_pattern(fpat, &pat_ty, subst);
                        hfields.push((None, fname.clone(), hp));
                    }
                }
                HirPatternKind::Record { fields: hfields }
            }
            TypedPatternKind::Tuple(elems) => {
                let elem_tys = match &pty {
                    HirType::Tuple(ts) => ts.clone(),
                    _ => Vec::new(),
                };
                let helems = elems
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        let ety = elem_tys
                            .get(i)
                            .cloned()
                            .unwrap_or_else(|| self.finalize_ty(&e.ty, subst, e.span));
                        self.specialize_pattern(e, &ety, subst)
                    })
                    .collect();
                HirPatternKind::Tuple(helems)
            }
            TypedPatternKind::Array { elems, rest } => {
                let elem_ty = match &pty {
                    HirType::Array(e, _) => (**e).clone(),
                    _ => HirType::Unit,
                };
                let helems = elems
                    .iter()
                    .map(|e| self.specialize_pattern(e, &elem_ty, subst))
                    .collect();
                let hrest = rest.as_ref().map(|(id, name, rty)| {
                    (*id, name.clone(), self.finalize_ty(rty, subst, pat.span))
                });
                HirPatternKind::Array {
                    elems: helems,
                    rest: hrest,
                }
            }
            TypedPatternKind::Or(alts) => HirPatternKind::Or(
                alts.iter()
                    .map(|a| self.specialize_pattern(a, &pty, subst))
                    .collect(),
            ),
        };
        HirPattern {
            kind,
            ty: pty,
            span: pat.span,
        }
    }

    /// Specializes a [`TypedStmt`] into an [`HirStmt`] under `subst`.
    ///
    /// Resolves field indices and container/element types for `FieldAssign` paths, emitting
    /// `E_MUT_ABSENT_OPTIONAL_FIELD` if code attempts to mutate an optional field omitted by
    /// the concrete record instantiation.
    fn specialize_stmt(&mut self, stmt: &TypedStmt, subst: &MonoSubst, depth: usize) -> HirStmt {
        match stmt {
            TypedStmt::Let {
                id,
                name,
                is_mut,
                ty,
                value,
                span,
            } => {
                let cty = self.finalize_ty(ty, subst, *span);
                let hval = self.specialize_expr(value, Some(&cty), subst, depth);
                HirStmt::Let {
                    id: *id,
                    name: name.clone(),
                    is_mut: *is_mut,
                    ty: cty,
                    value: hval,
                    span: *span,
                }
            }
            TypedStmt::LetPat {
                pattern,
                value,
                span,
            } => {
                let hval = self.specialize_expr(value, None, subst, depth);
                let hpat = self.specialize_pattern(pattern, &hval.ty, subst);
                HirStmt::LetPat {
                    pattern: hpat,
                    value: hval,
                    span: *span,
                }
            }
            TypedStmt::Assign {
                id,
                name,
                target_ty,
                value,
                span,
            } => {
                let cty = self.finalize_ty(target_ty, subst, *span);
                let hval = self.specialize_expr(value, Some(&cty), subst, depth);
                HirStmt::Assign {
                    id: *id,
                    name: name.clone(),
                    value: hval,
                    span: *span,
                }
            }
            TypedStmt::FieldAssign {
                target_id,
                target_name,
                target_ty,
                path,
                value,
                span,
            } => {
                let c_target_ty = self.finalize_ty(target_ty, subst, *span);
                let mut cur_ty = c_target_ty.clone();
                let mut hpath = Vec::with_capacity(path.len());
                for step in path {
                    match step {
                        TypedFieldStep::Field { name, span: fspan } => {
                            if let Some((idx, fty)) = self.lookup_concrete_field(&cur_ty, name) {
                                hpath.push(HirFieldStep::Field {
                                    name: name.clone(),
                                    index: idx,
                                    container_ty: cur_ty.clone(),
                                    field_ty: fty.clone(),
                                });
                                cur_ty = fty;
                            } else {
                                self.tc.diags.error(
                                    "E_MUT_ABSENT_OPTIONAL_FIELD",
                                    format!(
                                        "cannot mutate optional field `{name}` because concrete record `{cur_ty}` omits it"
                                    ),
                                    *fspan,
                                );
                                break;
                            }
                        }
                        TypedFieldStep::TupleIndex { index, .. } => {
                            let elem_ty = match &cur_ty {
                                HirType::Tuple(ts) => {
                                    ts.get(*index).cloned().unwrap_or(HirType::Unit)
                                }
                                _ => HirType::Unit,
                            };
                            hpath.push(HirFieldStep::TupleIndex {
                                index: *index,
                                container_ty: cur_ty.clone(),
                                elem_ty: elem_ty.clone(),
                            });
                            cur_ty = elem_ty;
                        }
                        TypedFieldStep::Index {
                            index,
                            index_expected,
                            ..
                        } => {
                            let c_idx = self.finalize_ty(index_expected, subst, index.span);
                            let h_idx = self.specialize_expr(index, Some(&c_idx), subst, depth);
                            let elem_ty = match &cur_ty {
                                HirType::Array(e, _) | HirType::DynArray(e) => (**e).clone(),
                                _ => HirType::Unit,
                            };
                            hpath.push(HirFieldStep::Index {
                                index: Box::new(h_idx),
                                container_ty: cur_ty.clone(),
                                elem_ty: elem_ty.clone(),
                            });
                            cur_ty = elem_ty;
                        }
                    }
                }
                let hval = self.specialize_expr(value, Some(&cur_ty), subst, depth);
                HirStmt::FieldAssign {
                    target_id: *target_id,
                    target_name: target_name.clone(),
                    target_ty: c_target_ty,
                    path: hpath,
                    value: hval,
                    span: *span,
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
                let c_target = self.finalize_ty(target_ty, subst, *span);
                let c_idx = self.finalize_ty(index_expected, subst, index.span);
                let c_val = self.finalize_ty(value_expected, subst, value.span);
                let h_idx = self.specialize_expr(index, Some(&c_idx), subst, depth);
                let h_val = self.specialize_expr(value, Some(&c_val), subst, depth);
                HirStmt::IndexAssign {
                    target_id: *target_id,
                    target_name: target_name.clone(),
                    target_ty: c_target,
                    index: h_idx,
                    value: h_val,
                    span: *span,
                }
            }
            TypedStmt::While { cond, body, span } => {
                let hcond = self.specialize_expr(cond, Some(&HirType::Bool), subst, depth);
                let hbody = self.specialize_block(body, Some(&HirType::Unit), subst, depth);
                HirStmt::While {
                    cond: hcond,
                    body: hbody,
                    span: *span,
                }
            }
            TypedStmt::WhileLet {
                pattern,
                scrutinee,
                body,
                span,
            } => {
                let hscrut = self.specialize_expr(scrutinee, None, subst, depth);
                let hpat = self.specialize_pattern(pattern, &hscrut.ty, subst);
                let hbody = self.specialize_block(body, Some(&HirType::Unit), subst, depth);
                HirStmt::WhileLet {
                    pattern: hpat,
                    scrutinee: hscrut,
                    body: hbody,
                    span: *span,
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
                let cvty = self.finalize_ty(var_ty, subst, *span);
                let hstart = self.specialize_expr(start, Some(&cvty), subst, depth);
                let hend = self.specialize_expr(end, Some(&cvty), subst, depth);
                let hbody = self.specialize_block(body, Some(&HirType::Unit), subst, depth);
                HirStmt::ForRange {
                    var_id: *var_id,
                    var_name: var_name.clone(),
                    var_ty: cvty,
                    start: hstart,
                    end: hend,
                    inclusive: *inclusive,
                    body: hbody,
                    span: *span,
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
                let cvty = self.finalize_ty(var_ty, subst, *span);
                let hiter = self.specialize_expr(iter, None, subst, depth);
                let hbody = self.specialize_block(body, Some(&HirType::Unit), subst, depth);
                HirStmt::ForCollection {
                    var_id: *var_id,
                    var_name: var_name.clone(),
                    var_ty: cvty,
                    iter: hiter,
                    body: hbody,
                    span: *span,
                }
            }
            TypedStmt::Expr(e) => HirStmt::Expr(self.specialize_expr(e, None, subst, depth)),
        }
    }

    /// Specializes a [`TypedExpr`] into a concrete [`HirExpr`] under `subst`, optionally
    /// wrapping the result with `wrap_widen` to match `expected` (e.g., `T -> T?`, numeric
    /// widening, or variant row widening).
    ///
    /// Handles deferred polymorphic behaviors including:
    /// - Canonical record field ordering and defaulting omitted optional fields to `null`.
    /// - In-place `RecordUpdate` preservation when layouts match vs. copy-construction on
    ///   row extensions or nominal-to-structural updates.
    /// - `BoxDyn` vtable construction, mutable adapter finalization, and metadata descriptors.
    /// - Structural reflection expansion via `expand_reflection`, forwarding user call-site
    ///   spans through `self.reflection_origins`.
    /// - Concrete interface dispatch (`Dispatch`) with fallback lowerings for built-in bounds
    ///   (`IndexMut`, `Ord`, `Index`, `Hashable`, `Display`, `Eq`).
    /// - Direct and intra-SCC polymorphic call specialization and call-graph edge recording.
    fn specialize_expr(
        &mut self,
        expr: &TypedExpr,
        expected: Option<&HirType>,
        subst: &MonoSubst,
        depth: usize,
    ) -> HirExpr {
        let own_ty = self.finalize_ty(&expr.ty, subst, expr.span);
        let span = expr.span;

        let base = match &expr.kind {
            TypedExprKind::IntLit { neg, raw } => {
                let target_ty = match expected {
                    Some(t @ HirType::Int(_)) => t.clone(),
                    _ => own_ty.clone(),
                };
                self.tc.build_int_lit_expr(*neg, *raw, &target_ty, span)
            }
            TypedExprKind::FloatLit(v) => {
                let target_ty = match expected {
                    Some(t @ HirType::Float(_)) => t.clone(),
                    _ => own_ty.clone(),
                };
                HirExpr {
                    kind: HirExprKind::FloatLit(*v),
                    ty: target_ty,
                    span,
                }
            }
            TypedExprKind::BoolLit(b) => HirExpr {
                kind: HirExprKind::BoolLit(*b),
                ty: HirType::Bool,
                span,
            },
            TypedExprKind::CharLit(c) => HirExpr {
                kind: HirExprKind::CharLit(*c),
                ty: HirType::Char,
                span,
            },
            TypedExprKind::StrLit(s) => HirExpr {
                kind: HirExprKind::StrLit(s.clone()),
                ty: HirType::Str,
                span,
            },
            TypedExprKind::BytesLit(b) => HirExpr {
                kind: HirExprKind::BytesLit(b.clone()),
                ty: HirType::DynArray(Box::new(HirType::Int(IntKind::U8))),
                span,
            },
            TypedExprKind::NullLit => {
                let target_ty = match expected {
                    Some(t @ HirType::Nullable(_)) => t.clone(),
                    _ => own_ty.clone(),
                };
                HirExpr {
                    kind: HirExprKind::NullLit,
                    ty: target_ty,
                    span,
                }
            }
            TypedExprKind::UnitLit => HirExpr {
                kind: HirExprKind::UnitLit,
                ty: HirType::Unit,
                span,
            },
            TypedExprKind::Local(id, name) => HirExpr {
                kind: HirExprKind::Local(*id, name.clone()),
                ty: own_ty.clone(),
                span,
            },
            TypedExprKind::UnwrapNullable(inner) => {
                let h = self.specialize_expr(inner, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::UnwrapNullable(Box::new(h)),
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::OptChain {
                scrutinee,
                binding,
                some_expr,
            } => {
                let h_scrut = self.specialize_expr(scrutinee, None, subst, depth);
                let b_ty = self.finalize_ty(&binding.2, subst, span);
                let h_some = self.specialize_expr(some_expr, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::OptChain {
                        scrutinee: Box::new(h_scrut),
                        binding: (binding.0, binding.1.clone(), b_ty),
                        some_expr: Box::new(h_some),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::Coalesce {
                lhs,
                rhs,
                target_ty,
            } => {
                let h_lhs = self.specialize_expr(lhs, None, subst, depth);
                let c_rhs_exp = self.finalize_ty(target_ty, subst, rhs.span);
                let h_rhs = self.specialize_expr(rhs, Some(&c_rhs_exp), subst, depth);
                HirExpr {
                    kind: HirExprKind::Coalesce {
                        lhs: Box::new(h_lhs),
                        rhs: Box::new(h_rhs),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::MakeRange {
                kind,
                start,
                end,
                elem_ty,
            } => {
                let c_elem = match expected {
                    Some(HirType::Range(_, Some(exp_e))) => Some((**exp_e).clone()),
                    _ => elem_ty.as_ref().map(|e| self.finalize_ty(e, subst, span)),
                };
                let h_start = start
                    .as_deref()
                    .map(|s| Box::new(self.specialize_expr(s, c_elem.as_ref(), subst, depth)));
                let h_end = end
                    .as_deref()
                    .map(|e| Box::new(self.specialize_expr(e, c_elem.as_ref(), subst, depth)));
                let r_ty = HirType::Range(*kind, c_elem.map(Box::new));
                HirExpr {
                    kind: HirExprKind::MakeRange {
                        kind: *kind,
                        start: h_start,
                        end: h_end,
                    },
                    ty: r_ty,
                    span,
                }
            }
            TypedExprKind::MakeVariant { tag, payloads } => {
                let arm_tys: Vec<HirType> = match &own_ty {
                    HirType::Variant(arms) => arms.get(tag).cloned().unwrap_or_default(),
                    HirType::CheckedOverflow(ok) if tag == "Ok" => vec![(**ok).clone()],
                    _ => Vec::new(),
                };
                let hps: Vec<HirExpr> = payloads
                    .iter()
                    .enumerate()
                    .map(|(i, p)| self.specialize_expr(p, arm_tys.get(i), subst, depth))
                    .collect();
                HirExpr {
                    kind: HirExprKind::MakeVariant {
                        tag: tag.clone(),
                        payloads: hps,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::MakeRecord { fields } => {
                // Order fields canonically for the concrete nominal/structural record type,
                // inserting `NullLit` for omitted optional nominal fields.
                let canonical_order = self.concrete_record_fields(&own_ty);
                let mut hfields = Vec::with_capacity(canonical_order.len());
                for (fname, fty) in canonical_order {
                    if let Some((_, val_expr)) = fields.iter().find(|(n, _)| n == &fname) {
                        let hv = self.specialize_expr(val_expr, Some(&fty), subst, depth);
                        hfields.push((fname, hv));
                    } else {
                        // Omitted optional field defaults to `null`!
                        hfields.push((
                            fname,
                            HirExpr {
                                kind: HirExprKind::NullLit,
                                ty: fty,
                                span,
                            },
                        ));
                    }
                }
                HirExpr {
                    kind: HirExprKind::MakeRecord { fields: hfields },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::RecordUpdate { base, updates } => {
                let h_base = self.specialize_expr(base, None, subst, depth);
                if h_base.ty == own_ty {
                    // Same concrete nominal or structural record layout -> preserve `RecordUpdate`
                    // so Stage 4 orders field reads and `Drop(base)` right before `AllocBoxedRecord` for FBIP!
                    let mut hupdates = Vec::with_capacity(updates.len());
                    for (fname, fexpr) in updates {
                        if let Some((idx, fty)) = self.lookup_concrete_field(&own_ty, fname) {
                            let hv = self.specialize_expr(fexpr, Some(&fty), subst, depth);
                            hupdates.push((idx, fname.clone(), hv));
                        }
                    }
                    HirExpr {
                        kind: HirExprKind::RecordUpdate {
                            base: Box::new(h_base),
                            updates: hupdates,
                        },
                        ty: own_ty.clone(),
                        span,
                    }
                } else {
                    // Row extension (`{ ..x, tag: "v1" }`) OR nominal-to-structural free update:
                    // evaluate `base` once into a temp local, then construct the target record.
                    let tmp_id = self.alloc_synth_local();
                    let tmp_name = "__rec_base".to_string();
                    let base_ty = h_base.ty.clone();
                    let let_stmt = HirStmt::Let {
                        id: tmp_id,
                        name: tmp_name.clone(),
                        is_mut: false,
                        ty: base_ty.clone(),
                        value: h_base,
                        span,
                    };
                    let target_fields = self.concrete_record_fields(&own_ty);
                    let mut hfields = Vec::with_capacity(target_fields.len());
                    for (fname, fty) in target_fields {
                        if let Some((_, fexpr)) = updates.iter().find(|(n, _)| n == &fname) {
                            let hv = self.specialize_expr(fexpr, Some(&fty), subst, depth);
                            hfields.push((fname, hv));
                        } else if let Some((idx, b_fty)) =
                            self.lookup_concrete_field(&base_ty, &fname)
                        {
                            let read = HirExpr {
                                kind: HirExprKind::FieldAccess {
                                    receiver: Box::new(HirExpr {
                                        kind: HirExprKind::Local(tmp_id, tmp_name.clone()),
                                        ty: base_ty.clone(),
                                        span,
                                    }),
                                    field: fname.clone(),
                                    field_index: idx,
                                },
                                ty: b_fty,
                                span,
                            };
                            hfields.push((fname, self.tc.wrap_widen(read, &fty)));
                        } else {
                            hfields.push((
                                fname,
                                HirExpr {
                                    kind: HirExprKind::NullLit,
                                    ty: fty,
                                    span,
                                },
                            ));
                        }
                    }
                    let make = HirExpr {
                        kind: HirExprKind::MakeRecord { fields: hfields },
                        ty: own_ty.clone(),
                        span,
                    };
                    HirExpr {
                        kind: HirExprKind::Block(HirBlock {
                            stmts: vec![let_stmt],
                            tail: Some(Box::new(make)),
                            ty: own_ty.clone(),
                            span,
                        }),
                        ty: own_ty.clone(),
                        span,
                    }
                }
            }
            TypedExprKind::MakeTuple(elems) => {
                let elem_tys: Vec<HirType> = match &own_ty {
                    HirType::Tuple(ts) => ts.clone(),
                    _ => Vec::new(),
                };
                let helems: Vec<HirExpr> = elems
                    .iter()
                    .enumerate()
                    .map(|(i, e)| self.specialize_expr(e, elem_tys.get(i), subst, depth))
                    .collect();
                HirExpr {
                    kind: HirExprKind::MakeTuple(helems),
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::TupleIndex { receiver, index } => {
                let h_recv = self.specialize_expr(receiver, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::TupleIndex {
                        receiver: Box::new(h_recv),
                        index: *index,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::MakeArray { elems, elem_ty } => {
                let c_ety = self.finalize_ty(elem_ty, subst, span);
                let helems: Vec<HirExpr> = elems
                    .iter()
                    .map(|e| self.specialize_expr(e, Some(&c_ety), subst, depth))
                    .collect();
                HirExpr {
                    kind: HirExprKind::MakeArray(helems),
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::MakeArrayRepeat {
                elem,
                elem_ty,
                count,
            } => {
                let c_ety = self.finalize_ty(elem_ty, subst, span);
                let h_elem = self.specialize_expr(elem, Some(&c_ety), subst, depth);
                let n = self.eval_const_dim(count, subst, span);
                HirExpr {
                    kind: HirExprKind::MakeArrayRepeat {
                        elem: Box::new(h_elem),
                        count: n,
                    },
                    ty: HirType::Array(Box::new(c_ety), n),
                    span,
                }
            }
            TypedExprKind::ConstParam(dim) => {
                let n = self.eval_const_dim(dim, subst, span);
                HirExpr {
                    kind: HirExprKind::UintLit(n as u128),
                    ty: HirType::Int(IntKind::Usize),
                    span,
                }
            }
            TypedExprKind::BoxDyn(value) => {
                let v = self.specialize_expr(value, None, subst, depth);
                let HirType::Dyn(key) = &own_ty else {
                    unreachable!()
                };
                let mut table = vec![];
                let recv = self.from_hir(&v.ty);
                let methods = self
                    .tc
                    .interfaces
                    .objects
                    .get(key)
                    .cloned()
                    .unwrap_or_default();
                for method in &methods {
                    let mut tuple = vec![recv.clone()];
                    tuple.extend(method.arguments.clone());
                    if let Some(head) = self.tc.select_impl(&method.interface, &tuple, span) {
                        if let Some((&idx, _)) =
                            self.tc.interfaces.methods.iter().find(|(_, m)| {
                                m.head == head && m.name == method.signature.name.node
                            })
                            && let Some(id) = self.dyn_adapter(idx, &own_ty, &v.ty, depth, span)
                        {
                            table.push(id);
                        }
                    } else if self.tc.builtin_bound(&method.interface, &tuple)
                        && let Some(id) = self.builtin_adapter(&method.interface, &v.ty, span)
                    {
                        table.push(id);
                    }
                }
                if table.is_empty() || table.len() != methods.len() {
                    self.tc.diags.error(
                        "E_UNSATISFIED_BOUND",
                        format!("{} cannot be converted to dyn {key}", v.ty),
                        span,
                    );
                    HirExpr {
                        kind: HirExprKind::UnitLit,
                        ty: HirType::Unit,
                        span,
                    }
                } else {
                    let meta = self.descriptor(&v.ty, span);
                    // Rewrite mutable method adapters only after the full vtable is assembled
                    // so each returned updated object carries every sibling entry.
                    for (method, &id) in methods.iter().zip(&table) {
                        if method.signature.params.first().is_some_and(|p| p.is_mut) {
                            self.finish_mut_adapter(id, &own_ty, meta, &table);
                        }
                    }
                    HirExpr {
                        kind: HirExprKind::MakeClosure {
                            fn_id: table[0],
                            captures: vec![v],
                            vtable: Some((meta, table)),
                        },
                        ty: own_ty.clone(),
                        span,
                    }
                }
            }
            TypedExprKind::DynCall {
                receiver,
                mut_local,
                slot,
                args,
            } => {
                let callee = Box::new(self.specialize_expr(receiver, None, subst, depth));
                let args = args
                    .iter()
                    .map(|(a, t)| {
                        let exp = self.finalize_ty(t, subst, span);
                        self.specialize_expr(a, Some(&exp), subst, depth)
                    })
                    .collect();
                HirExpr {
                    kind: HirExprKind::CallIndirect {
                        callee,
                        mut_local: *mut_local,
                        slot: Some(*slot),
                        args,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::Reflect { op, target, input } => {
                let origin = self
                    .reflection_origins
                    .get(&self.active)
                    .copied()
                    .unwrap_or(span);
                let target = self.finalize_ty(target, subst, span);
                let input = input
                    .as_ref()
                    .map(|v| self.specialize_expr(v, None, subst, depth));
                self.expand_reflection(op, target, input, own_ty.clone(), subst, depth, origin)
            }
            TypedExprKind::Meta { target, value } => {
                let t = self.finalize_ty(target, subst, span);
                // Dynamic trait objects resolve their runtime metadata through vtable slot 0
                // instead of a statically known `.rodata` descriptor constant.
                if matches!(t, HirType::Dyn(_))
                    && let Some(v) = value
                {
                    let callee = Box::new(self.specialize_expr(v, None, subst, depth));
                    return HirExpr {
                        kind: HirExprKind::CallIndirect {
                            callee,
                            mut_local: None,
                            slot: Some(0),
                            args: vec![],
                        },
                        ty: own_ty,
                        span,
                    };
                }
                let desc = HirExpr {
                    kind: HirExprKind::ConstRef(self.descriptor(&t, span)),
                    ty: own_ty.clone(),
                    span,
                };
                if let Some(v) = value {
                    let e = self.specialize_expr(v, None, subst, depth);
                    HirExpr {
                        kind: HirExprKind::Block(HirBlock {
                            stmts: vec![HirStmt::Expr(e)],
                            tail: Some(Box::new(desc)),
                            ty: own_ty.clone(),
                            span,
                        }),
                        ty: own_ty.clone(),
                        span,
                    }
                } else {
                    desc
                }
            }
            TypedExprKind::ConstRef { const_id } => HirExpr {
                kind: HirExprKind::ConstRef(*const_id),
                ty: own_ty.clone(),
                span,
            },
            TypedExprKind::MakeClosure { fn_id, captures } => {
                let h_caps: Vec<HirExpr> = captures
                    .iter()
                    .map(|c| self.specialize_expr(c, None, subst, depth))
                    .collect();
                let spec_id = self.enqueue_specialization(fn_id.0 as usize, subst.clone(), depth + 1);
                HirExpr {
                    kind: HirExprKind::MakeClosure {
                        vtable: None,
                        fn_id: spec_id,
                        captures: h_caps,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::FnValue {
                target_fn,
                call_inst,
                display_name,
            } => {
                let orig_idx = target_fn.0 as usize;
                let (spec_target_id, spec_target_name) = if let Some(inst) = call_inst {
                    let callee_subst = self.build_callee_subst(inst, subst, span);
                    let spec_id =
                        self.enqueue_specialization(orig_idx, callee_subst.clone(), depth + 1);
                    let key = MonoFnKey::new(orig_idx, &callee_subst);
                    let name = self
                        .fn_cache
                        .get(&key)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| self.tc.fn_sigs[orig_idx].name.clone());
                    (spec_id, name)
                } else {
                    let id = self.enqueue_specialization(orig_idx, MonoSubst::default(), depth + 1);
                    (id, self.tc.fn_sigs[orig_idx].name.clone())
                };
                let adapter_id = self.get_or_create_fn_value_adapter(
                    spec_target_id,
                    &spec_target_name,
                    display_name,
                    &own_ty,
                    span,
                );
                HirExpr {
                    kind: HirExprKind::FnValue {
                        fn_id: adapter_id,
                        display_name: display_name.clone(),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::LoadCapture { index } => HirExpr {
                kind: HirExprKind::LoadCapture { index: *index },
                ty: own_ty.clone(),
                span,
            },
            TypedExprKind::CallIndirect {
                callee,
                args,
                mut_local,
            } => {
                let h_callee = self.specialize_expr(callee, None, subst, depth);
                let mut h_args = Vec::with_capacity(args.len());
                for (a, exp) in args {
                    let ce = self.finalize_ty(exp, subst, a.span);
                    h_args.push(self.specialize_expr(a, Some(&ce), subst, depth));
                }
                HirExpr {
                    kind: HirExprKind::CallIndirect {
                        slot: None,
                        mut_local: *mut_local,
                        callee: Box::new(h_callee),
                        args: h_args,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::CollectionMap { receiver, func } => {
                let h_recv = self.specialize_expr(receiver, None, subst, depth);
                let h_func = self.specialize_expr(func, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::CollectionMap {
                        receiver: Box::new(h_recv),
                        func: Box::new(h_func),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::CollectionFilter { receiver, func } => {
                let h_recv = self.specialize_expr(receiver, None, subst, depth);
                let h_func = self.specialize_expr(func, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::CollectionFilter {
                        receiver: Box::new(h_recv),
                        func: Box::new(h_func),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::CollectionFold {
                receiver,
                init,
                func,
            } => {
                let h_recv = self.specialize_expr(receiver, None, subst, depth);
                let h_init = self.specialize_expr(init, Some(&own_ty), subst, depth);
                let h_func = self.specialize_expr(func, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::CollectionFold {
                        receiver: Box::new(h_recv),
                        init: Box::new(h_init),
                        func: Box::new(h_func),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::WrapNominal { inner, inner_expected } => {
                let c_exp = self.finalize_ty(inner_expected, subst, inner.span);
                let h_inner = self.specialize_expr(inner, Some(&c_exp), subst, depth);
                HirExpr {
                    kind: HirExprKind::WrapNominal(Box::new(h_inner)),
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::UnwrapNominal(inner) => {
                let h_inner = self.specialize_expr(inner, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::UnwrapNominal(Box::new(h_inner)),
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::StrConcat { lhs, rhs } => {
                let hl = self.specialize_expr(lhs, Some(&HirType::Str), subst, depth);
                let hr = self.specialize_expr(rhs, Some(&HirType::Str), subst, depth);
                HirExpr {
                    kind: HirExprKind::StrConcat {
                        lhs: Box::new(hl),
                        rhs: Box::new(hr),
                    },
                    ty: HirType::Str,
                    span,
                }
            }
            TypedExprKind::ToStr(inner) => {
                let hi = self.specialize_expr(inner, None, subst, depth);
                match self.try_call_unary_interface(
                    "Display",
                    "to_str",
                    hi,
                    HirType::Str,
                    subst,
                    depth,
                    span,
                ) {
                    Ok(call) => call,
                    Err(hi) => HirExpr {
                        kind: HirExprKind::ToStr(Box::new(hi)),
                        ty: HirType::Str,
                        span,
                    },
                }
            }
            TypedExprKind::Hash(inner) => {
                let hi = self.specialize_expr(inner, None, subst, depth);
                match self.try_call_unary_interface(
                    "Hashable",
                    "hash",
                    hi,
                    HirType::Int(IntKind::U64),
                    subst,
                    depth,
                    span,
                ) {
                    Ok(call) => call,
                    Err(hi) => HirExpr {
                        kind: HirExprKind::Hash(Box::new(hi)),
                        ty: HirType::Int(IntKind::U64),
                        span,
                    },
                }
            }
            TypedExprKind::Index {
                receiver,
                index,
                index_expected,
            } => {
                let h_recv = self.specialize_expr(receiver, None, subst, depth);
                let c_idx = self.finalize_ty(index_expected, subst, index.span);
                let h_idx = self.specialize_expr(index, Some(&c_idx), subst, depth);
                HirExpr {
                    kind: HirExprKind::Index {
                        receiver: Box::new(h_recv),
                        index: Box::new(h_idx),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::FieldAccess { receiver, field } => {
                let h_recv = self.specialize_expr(receiver, None, subst, depth);
                if h_recv.ty == HirType::RcStats {
                    HirExpr {
                        kind: HirExprKind::FieldAccess {
                            receiver: Box::new(h_recv),
                            field: field.clone(),
                            field_index: 0,
                        },
                        ty: own_ty.clone(),
                        span,
                    }
                } else if let Some((idx, c_fty)) = self.lookup_concrete_field(&h_recv.ty, field) {
                    let read = HirExpr {
                        kind: HirExprKind::FieldAccess {
                            receiver: Box::new(h_recv),
                            field: field.clone(),
                            field_index: idx,
                        },
                        ty: c_fty,
                        span,
                    };
                    self.tc.wrap_widen(read, &own_ty)
                } else {
                    // Absent optional field in monomorphized record (`LANGUAGE.md §3.3`):
                    // lowers directly to constant `null` (preserving any receiver side effects)!
                    let null_expr = HirExpr {
                        kind: HirExprKind::NullLit,
                        ty: own_ty.clone(),
                        span,
                    };
                    if matches!(h_recv.kind, HirExprKind::Local(_, _)) {
                        null_expr
                    } else {
                        HirExpr {
                            kind: HirExprKind::Block(HirBlock {
                                stmts: vec![HirStmt::Expr(h_recv)],
                                tail: Some(Box::new(null_expr)),
                                ty: own_ty.clone(),
                                span,
                            }),
                            ty: own_ty.clone(),
                            span,
                        }
                    }
                }
            }
            TypedExprKind::Try {
                scrutinee,
                ok_ty,
                target_ret_ty,
            } => {
                let h_scrut = self.specialize_expr(scrutinee, None, subst, depth);
                let c_ok = self.finalize_ty(ok_ty, subst, span);
                let c_ret = self.finalize_ty(target_ret_ty, subst, span);
                HirExpr {
                    kind: HirExprKind::Try {
                        scrutinee: Box::new(h_scrut),
                        ok_ty: c_ok,
                        target_ret_ty: c_ret,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::CtorCall { op, args } => {
                let mut hargs = Vec::with_capacity(args.len());
                for (a, exp) in args {
                    let ce = self.finalize_ty(exp, subst, a.span);
                    let arg = self.specialize_expr(a, Some(&ce), subst, depth);
                    if matches!(
                        op,
                        CtorOp::Concurrent(ConcOp::Spawn { .. } | ConcOp::Ask | ConcOp::AskTimeout)
                    ) && let HirExprKind::MakeClosure { fn_id, .. } = &arg.kind
                    {
                        // Track spawned/actor closure bodies so their effects propagate to the caller.
                        self.edges.push((self.active, *fn_id));
                    }
                    hargs.push(arg);
                }
                HirExpr {
                    kind: HirExprKind::CtorCall {
                        op: *op,
                        args: hargs,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::MethodCall { receiver, op, args } => {
                let h_recv = self.specialize_expr(receiver, None, subst, depth);
                let mut hargs = Vec::with_capacity(args.len());
                for (a, exp) in args {
                    let ce = self.finalize_ty(exp, subst, a.span);
                    hargs.push(self.specialize_expr(a, Some(&ce), subst, depth));
                }
                HirExpr {
                    kind: HirExprKind::MethodCall {
                        receiver: Box::new(h_recv),
                        op: *op,
                        args: hargs,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::MutMethodCall {
                place,
                target_id,
                target_name,
                target_ty,
                op,
                args,
            } => {
                let c_tty = self.finalize_ty(target_ty, subst, span);
                let mut hargs = Vec::with_capacity(args.len());
                for (a, exp) in args {
                    let ce = self.finalize_ty(exp, subst, a.span);
                    hargs.push(self.specialize_expr(a, Some(&ce), subst, depth));
                }
                HirExpr {
                    kind: HirExprKind::MutMethodCall {
                        place: place
                            .as_ref()
                            .map(|p| Box::new(self.specialize_expr(p, None, subst, depth))),
                        target_id: *target_id,
                        target_name: target_name.clone(),
                        target_ty: c_tty,
                        op: *op,
                        args: hargs,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::TestingAssert { cond, msg } => {
                let hc = self.specialize_expr(cond, Some(&HirType::Bool), subst, depth);
                let hm = msg
                    .as_deref()
                    .map(|m| Box::new(self.specialize_expr(m, Some(&HirType::Str), subst, depth)));
                HirExpr {
                    kind: HirExprKind::TestingAssert {
                        cond: Box::new(hc),
                        msg: hm,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::TestingAssertEq {
                actual,
                expected: exp_val,
                operand_ty,
                negate,
            } => {
                let cj = self.finalize_ty(operand_ty, subst, span);
                let ha = self.specialize_expr(actual, Some(&cj), subst, depth);
                let he = self.specialize_expr(exp_val, Some(&cj), subst, depth);
                if self.has_custom_eq(&cj, span) {
                    let eq = self.emit_eq(ha, he, &cj, depth, span);
                    let cond = if *negate {
                        HirExpr {
                            kind: HirExprKind::Unary {
                                op: HirUnaryOp::Not,
                                expr: Box::new(eq),
                            },
                            ty: HirType::Bool,
                            span,
                        }
                    } else {
                        eq
                    };
                    HirExpr {
                        kind: HirExprKind::TestingAssert {
                            cond: Box::new(cond),
                            msg: None,
                        },
                        ty: own_ty.clone(),
                        span,
                    }
                } else {
                    HirExpr {
                        kind: HirExprKind::TestingAssertEq {
                            actual: Box::new(ha),
                            expected: Box::new(he),
                            negate: *negate,
                        },
                        ty: own_ty.clone(),
                        span,
                    }
                }
            }
            TypedExprKind::TestingFail { msg } => {
                let hm = self.specialize_expr(msg, Some(&HirType::Str), subst, depth);
                HirExpr {
                    kind: HirExprKind::TestingFail { msg: Box::new(hm) },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::TestingRcStats { body } => HirExpr {
                kind: HirExprKind::TestingRcStats {
                    body: self.specialize_block(body, None, subst, depth),
                },
                ty: HirType::RcStats,
                span,
            },
            TypedExprKind::TestingAssertNoLeaks { body } => HirExpr {
                kind: HirExprKind::TestingAssertNoLeaks {
                    body: self.specialize_block(body, None, subst, depth),
                },
                ty: own_ty.clone(),
                span,
            },
            TypedExprKind::TestingExpectExit {
                expected_code,
                thunk_id,
            } => {
                let hc = self.specialize_expr(
                    expected_code,
                    Some(&HirType::Int(IntKind::I32)),
                    subst,
                    depth,
                );
                HirExpr {
                    kind: HirExprKind::TestingExpectExit {
                        expected_code: Box::new(hc),
                        thunk_id: *thunk_id,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::Unary { op, expr: inner } => {
                let h = self.specialize_expr(inner, Some(&own_ty), subst, depth);
                HirExpr {
                    kind: HirExprKind::Unary {
                        op: *op,
                        expr: Box::new(h),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::Binary {
                op,
                lhs,
                rhs,
                operand_ty,
            } => {
                let op_ty = self.finalize_ty(operand_ty, subst, span);
                let hl = self.specialize_expr(lhs, Some(&op_ty), subst, depth);
                let hr = self.specialize_expr(rhs, Some(&op_ty), subst, depth);
                // Handle deferred generic `+` on `Str` or ordering check on polymorphic `<`/`<=`/`>`/`>=`!
                if *op == HirBinaryOp::Add && op_ty == HirType::Str {
                    HirExpr {
                        kind: HirExprKind::StrConcat {
                            lhs: Box::new(hl),
                            rhs: Box::new(hr),
                        },
                        ty: HirType::Str,
                        span,
                    }
                } else if matches!(op, HirBinaryOp::Eq | HirBinaryOp::Ne)
                    && self.has_custom_eq(&op_ty, span)
                {
                    let eq = self.emit_eq(hl, hr, &op_ty, depth, span);
                    if *op == HirBinaryOp::Ne {
                        HirExpr {
                            kind: HirExprKind::Unary {
                                op: HirUnaryOp::Not,
                                expr: Box::new(eq),
                            },
                            ty: HirType::Bool,
                            span,
                        }
                    } else {
                        eq
                    }
                } else {
                    if matches!(
                        op,
                        HirBinaryOp::Lt | HirBinaryOp::Le | HirBinaryOp::Gt | HirBinaryOp::Ge
                    ) && !(op_ty.is_numeric() || matches!(op_ty, HirType::Char | HirType::Str))
                    {
                        self.tc.diags.error(
                            "E_TYPE_MISMATCH",
                            format!("ordering operator cannot be applied to `{op_ty}`"),
                            span,
                        );
                    }
                    HirExpr {
                        kind: HirExprKind::Binary {
                            op: *op,
                            lhs: Box::new(hl),
                            rhs: Box::new(hr),
                        },
                        ty: own_ty.clone(),
                        span,
                    }
                }
            }
            TypedExprKind::TruncCast { to, expr: inner } => {
                let h = self.specialize_expr(inner, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::TruncCast {
                        from: h.ty.clone(),
                        to: to.clone(),
                        expr: Box::new(h),
                    },
                    ty: to.clone(),
                    span,
                }
            }
            TypedExprKind::TryCast { to, expr: inner } => {
                let h = self.specialize_expr(inner, None, subst, depth);
                HirExpr {
                    kind: HirExprKind::TryCast {
                        from: h.ty.clone(),
                        to: to.clone(),
                        expr: Box::new(h),
                    },
                    ty: HirType::CheckedOverflow(Box::new(to.clone())),
                    span,
                }
            }
            TypedExprKind::Dispatch {
                interface,
                method,
                params,
                args,
            } => {
                let mut hargs = vec![];
                for a in args {
                    let t = self.finalize_ty(&a.param_ty, subst, span);
                    hargs.push(HirCallArg {
                        expr: self.specialize_expr(&a.expr, Some(&t), subst, depth),
                        mut_local: a.mut_local,
                    });
                }
                let mut tuple = vec![self.from_hir(&hargs[0].expr.ty)];
                for p in params {
                    let h = self.finalize_ty(p, subst, span);
                    tuple.push(self.from_hir(&h));
                }
                let selected = self.tc.select_impl(interface, &tuple, span).and_then(|id| {
                    self.tc
                        .interfaces
                        .methods
                        .iter()
                        .find(|(_, m)| m.head == id && m.name == *method)
                        .map(|(&idx, _)| idx)
                });
                if let Some(idx) = selected {
                    let (ps, ret, inst) = self.tc.instantiate_fn_scheme(idx, &[], span);
                    for ((_, p), a) in ps.iter().zip(&hargs) {
                        let t = self.from_hir(&a.expr.ty);
                        if self.tc.unify_types(&t, p, span).is_err() {
                            self.tc.diags.error(
                                "E_IMPL_SIGNATURE",
                                "incompatible specialized parameter",
                                span,
                            );
                        }
                    }
                    let out = self.from_hir(&own_ty);
                    if self.tc.unify_types(&ret, &out, span).is_err() {
                        self.tc.diags.error(
                            "E_IMPL_SIGNATURE",
                            "incompatible specialized return type",
                            span,
                        );
                    }
                    let sub = inst
                        .as_ref()
                        .map(|i| self.build_callee_subst(i, subst, span))
                        .unwrap_or_default();
                    let callee = self.enqueue_specialization(idx, sub, depth + 1);
                    self.edges.push((self.active, callee));
                    if self.tc.fn_sigs[idx].is_effectful
                        && self.out_fns.get(self.active.0 as usize).is_some()
                        && !self.tc.fn_sigs[self.active_idx].is_effectful
                    {
                        self.tc.diags.error(
                            "E_EFFECT_IN_PURE_FN",
                            "effectful interface specialization in pure function",
                            span,
                        );
                    }
                    HirExpr {
                        kind: HirExprKind::Call {
                            callee,
                            callee_name: method.clone(),
                            args: hargs,
                        },
                        ty: own_ty.clone(),
                        span,
                    }
                } else {
                    // Fall back to direct HIR lowering for compiler-provided interface bounds.
                    if interface == "IndexMut"
                        && method == "index_set"
                        && hargs.len() == 3
                        && self.tc.builtin_bound(interface, &tuple)
                        && let HirExprKind::Local(id, name) = &hargs[0].expr.kind
                    {
                        let stmt = HirStmt::IndexAssign {
                            target_id: *id,
                            target_name: name.clone(),
                            target_ty: hargs[0].expr.ty.clone(),
                            index: hargs[1].expr.clone(),
                            value: hargs[2].expr.clone(),
                            span,
                        };
                        return HirExpr {
                            kind: HirExprKind::Block(HirBlock {
                                stmts: vec![stmt],
                                tail: None,
                                ty: HirType::Unit,
                                span,
                            }),
                            ty: HirType::Unit,
                            span,
                        };
                    }
                    if interface == "Ord"
                        && hargs.len() == 2
                        && self.tc.builtin_bound(interface, &tuple)
                    {
                        return self.builtin_cmp(hargs, own_ty, span);
                    }
                    if interface == "Index"
                        && hargs.len() == 2
                        && self.tc.builtin_bound(interface, &tuple)
                    {
                        let receiver = Box::new(hargs.remove(0).expr);
                        let index = Box::new(hargs.remove(0).expr);
                        return HirExpr {
                            kind: HirExprKind::Index { receiver, index },
                            ty: own_ty,
                            span,
                        };
                    }
                    if hargs.len() == 1 && (interface == "Hashable" || interface == "Display") {
                        let arg = Box::new(hargs.remove(0).expr);
                        let kind = if interface == "Hashable" {
                            HirExprKind::Hash(arg)
                        } else {
                            HirExprKind::ToStr(arg)
                        };
                        return HirExpr {
                            kind,
                            ty: own_ty,
                            span,
                        };
                    }
                    if interface == "Eq" && hargs.len() == 2 {
                        let lhs = hargs.remove(0).expr;
                        let rhs = hargs.remove(0).expr;
                        let op_ty = lhs.ty.clone();
                        if self.has_custom_eq(&op_ty, span) {
                            return self.emit_eq(lhs, rhs, &op_ty, depth, span);
                        }
                        return HirExpr {
                            kind: HirExprKind::Binary {
                                op: HirBinaryOp::Eq,
                                lhs: Box::new(lhs),
                                rhs: Box::new(rhs),
                            },
                            ty: own_ty,
                            span,
                        };
                    }
                    self.tc.diags.error(
                        "E_UNSATISFIED_BOUND",
                        format!("no implementation for {interface}.{method}"),
                        span,
                    );
                    HirExpr {
                        kind: HirExprKind::UnitLit,
                        ty: HirType::Unit,
                        span,
                    }
                }
            }
            TypedExprKind::Call {
                callee,
                callee_name,
                args,
                call_inst,
            } => {
                let mut hargs = Vec::with_capacity(args.len());
                for TypedCallArg {
                    expr: a,
                    param_ty,
                    mut_local,
                } in args
                {
                    let c_pty = self.finalize_ty(param_ty, subst, a.span);
                    hargs.push(HirCallArg {
                        expr: self.specialize_expr(a, Some(&c_pty), subst, depth),
                        mut_local: *mut_local,
                    });
                }

                let orig_idx = callee.0 as usize;
                let (target_fn_id, target_name) = if let Some(inst) = call_inst {
                    let callee_subst = self.build_callee_subst(inst, subst, span);
                    let spec_id =
                        self.enqueue_specialization(orig_idx, callee_subst.clone(), depth + 1);
                    let key = MonoFnKey::new(orig_idx, &callee_subst);
                    let name = self
                        .fn_cache
                        .get(&key)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| callee_name.clone());
                    (spec_id, name)
                } else if self.tc.fn_sigs[orig_idx].is_polymorphic {
                    // Intra-SCC recursive or mutually-recursive call to a polymorphic function
                    // whose scheme was generalized after the SCC finished type checking:
                    // resolve its scheme variables directly under the caller's active `subst`.
                    let scheme = self.tc.fn_sigs[orig_idx].scheme.clone();
                    let mut callee_subst = MonoSubst::default();
                    for v in &scheme.type_vars {
                        let concrete = self.finalize_ty(&Ty::Var(*v), subst, span);
                        callee_subst.type_vars.insert(*v, concrete);
                    }
                    for c in &scheme.const_vars {
                        let concrete = self.eval_const_dim(&ConstDim::Var(*c), subst, span);
                        callee_subst.const_vars.insert(*c, concrete);
                    }
                    for (r, _) in &scheme.record_rows {
                        let concrete = self.resolve_mono_record_row(*r, subst, span);
                        callee_subst.record_rows.insert(*r, concrete);
                    }
                    for (vr, _) in &scheme.variant_rows {
                        let concrete = self.resolve_mono_variant_row(*vr, subst, span);
                        callee_subst.variant_rows.insert(*vr, concrete);
                    }
                    let spec_id =
                        self.enqueue_specialization(orig_idx, callee_subst.clone(), depth + 1);
                    let key = MonoFnKey::new(orig_idx, &callee_subst);
                    let name = self
                        .fn_cache
                        .get(&key)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| callee_name.clone());
                    (spec_id, name)
                } else {
                    let id = self.enqueue_specialization(orig_idx, MonoSubst::default(), depth + 1);
                    (id, self.tc.fn_sigs[orig_idx].name.clone())
                };

                let callee_sig = &self.tc.fn_sigs[orig_idx];
                if callee_sig.is_polymorphic
                    && self.tc.reflection_modules.contains(&callee_sig.module_id)
                {
                    // Propagate the outermost user call site through reflection helpers so
                    // compile-time reflection errors point at user code rather than stdlib internals.
                    let origin = self
                        .reflection_origins
                        .get(&self.active)
                        .copied()
                        .unwrap_or(span);
                    self.reflection_origins
                        .entry(target_fn_id)
                        .or_insert(origin);
                }
                self.edges.push((self.active, target_fn_id));
                HirExpr {
                    kind: HirExprKind::Call {
                        callee: target_fn_id,
                        callee_name: target_name,
                        args: hargs,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::CallIntrinsic { intrinsic, args } => {
                let mut hargs = Vec::with_capacity(args.len());
                for a in args {
                    let exp = match intrinsic {
                        Intrinsic::IoExit => Some(HirType::Int(IntKind::I64)),
                        Intrinsic::Panic => Some(HirType::Str),
                        Intrinsic::BitAnd
                        | Intrinsic::BitOr
                        | Intrinsic::BitXor
                        | Intrinsic::BitNot
                        | Intrinsic::Shl
                        | Intrinsic::Shr => Some(own_ty.clone()),
                        _ => None,
                    };
                    hargs.push(self.specialize_expr(a, exp.as_ref(), subst, depth));
                }
                if matches!(intrinsic, Intrinsic::IoPrintln | Intrinsic::IoEprintln)
                    && hargs.len() == 1
                {
                    let arg = hargs.pop().unwrap();
                    let formatted = match self.try_call_unary_interface(
                        "Display",
                        "to_str",
                        arg,
                        HirType::Str,
                        subst,
                        depth,
                        span,
                    ) {
                        Ok(call) => call,
                        Err(orig) => orig,
                    };
                    hargs.push(formatted);
                }
                HirExpr {
                    kind: HirExprKind::CallIntrinsic {
                        intrinsic: *intrinsic,
                        args: hargs,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::Block(b) => {
                let hb = self.specialize_block(b, Some(&own_ty), subst, depth);
                HirExpr {
                    ty: hb.ty.clone(),
                    kind: HirExprKind::Block(hb),
                    span,
                }
            }
            TypedExprKind::If {
                cond,
                then_block,
                else_branch,
            } => {
                let hc = self.specialize_expr(cond, Some(&HirType::Bool), subst, depth);
                let ht = self.specialize_block(then_block, Some(&own_ty), subst, depth);
                let he = else_branch
                    .as_deref()
                    .map(|el| Box::new(self.specialize_expr(el, Some(&own_ty), subst, depth)));
                HirExpr {
                    kind: HirExprKind::If {
                        cond: Box::new(hc),
                        then_block: ht,
                        else_branch: he,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::MatchChecked {
                scrutinee,
                ok_binding,
                ok_body,
                overflow_body,
            } => {
                let hs = self.specialize_expr(scrutinee, None, subst, depth);
                let hb = ok_binding
                    .as_ref()
                    .map(|(id, name, ty)| (*id, name.clone(), self.finalize_ty(ty, subst, span)));
                let ho = self.specialize_expr(ok_body, Some(&own_ty), subst, depth);
                let hov = self.specialize_expr(overflow_body, Some(&own_ty), subst, depth);
                HirExpr {
                    kind: HirExprKind::MatchChecked {
                        scrutinee: Box::new(hs),
                        ok_binding: hb,
                        ok_body: Box::new(ho),
                        overflow_body: Box::new(hov),
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::Match { scrutinee, arms } => {
                let h_scrut = self.specialize_expr(scrutinee, None, subst, depth);
                let mut harms = Vec::with_capacity(arms.len());
                for TypedMatchArm {
                    pattern,
                    guard,
                    body,
                } in arms
                {
                    let hp = self.specialize_pattern(pattern, &h_scrut.ty, subst);
                    let hg = guard
                        .as_ref()
                        .map(|g| self.specialize_expr(g, Some(&HirType::Bool), subst, depth));
                    let hb = self.specialize_expr(body, Some(&own_ty), subst, depth);
                    harms.push(HirMatchArm {
                        pattern: hp,
                        guard: hg,
                        body: hb,
                    });
                }
                HirExpr {
                    kind: HirExprKind::Match {
                        scrutinee: Box::new(h_scrut),
                        arms: harms,
                    },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::Loop { body } => {
                let hb = self.specialize_block(body, Some(&HirType::Unit), subst, depth);
                HirExpr {
                    kind: HirExprKind::Loop { body: hb },
                    ty: own_ty.clone(),
                    span,
                }
            }
            TypedExprKind::Break { value, target_ty } => {
                let cty = self.finalize_ty(target_ty, subst, span);
                let hval = value
                    .as_deref()
                    .map(|v| Box::new(self.specialize_expr(v, Some(&cty), subst, depth)));
                HirExpr {
                    kind: HirExprKind::Break { value: hval },
                    ty: HirType::Never,
                    span,
                }
            }
            TypedExprKind::Continue => HirExpr {
                kind: HirExprKind::Continue,
                ty: HirType::Never,
                span,
            },
            TypedExprKind::Return { value, target_ty } => {
                let cty = self.finalize_ty(target_ty, subst, span);
                let hval = value
                    .as_deref()
                    .map(|v| Box::new(self.specialize_expr(v, Some(&cty), subst, depth)));
                HirExpr {
                    kind: HirExprKind::Return { value: hval },
                    ty: HirType::Never,
                    span,
                }
            }
        };

        if let Some(exp) = expected {
            self.tc.wrap_widen(base, exp)
        } else {
            base
        }
    }

    /// Lowers a built-in `Ord.cmp` call into nested primitive `>` and `<` comparisons
    /// returning `#Greater`, `#Less`, or `#Equal`.
    ///
    /// Binds both operands to synthetic locals first so side-effecting arguments are
    /// evaluated exactly once before the two comparisons.
    fn builtin_cmp(&mut self, args: Vec<HirCallArg>, ty: HirType, span: Span) -> HirExpr {
        let mut stmts = vec![];
        let mut locals = vec![];
        for arg in args {
            let id = self.alloc_synth_local();
            let name = format!("cmp_{}", id.0);
            let operand = arg.expr.ty.clone();
            locals.push(HirExpr {
                kind: HirExprKind::Local(id, name.clone()),
                ty: operand.clone(),
                span,
            });
            stmts.push(HirStmt::Let {
                id,
                name,
                is_mut: false,
                ty: operand,
                value: arg.expr,
                span,
            });
        }
        let variant = |tag: &str| HirExpr {
            kind: HirExprKind::MakeVariant {
                tag: tag.into(),
                payloads: vec![],
            },
            ty: ty.clone(),
            span,
        };
        let mut result = variant("Equal");
        for (op, tag) in [(HirBinaryOp::Gt, "Greater"), (HirBinaryOp::Lt, "Less")] {
            let cond = HirExpr {
                kind: HirExprKind::Binary {
                    op,
                    lhs: Box::new(locals[0].clone()),
                    rhs: Box::new(locals[1].clone()),
                },
                ty: HirType::Bool,
                span,
            };
            let then_block = HirBlock {
                stmts: vec![],
                tail: Some(Box::new(variant(tag))),
                ty: ty.clone(),
                span,
            };
            result = HirExpr {
                kind: HirExprKind::If {
                    cond: Box::new(cond),
                    then_block,
                    else_branch: Some(Box::new(result)),
                },
                ty: ty.clone(),
                span,
            };
        }
        HirExpr {
            kind: HirExprKind::Block(HirBlock {
                stmts,
                tail: Some(Box::new(result)),
                ty: ty.clone(),
                span,
            }),
            ty,
            span,
        }
    }

    /// Returns `true` if `ty` (or any nested field/element inside it) is a nominal type with
    /// an explicit `impl Eq` that must be dispatched instead of raw structural field comparison.
    fn has_custom_eq(&mut self, ty: &HirType, span: Span) -> bool {
        let mut seen = HashSet::new();
        self.has_custom_eq_rec(ty, &mut seen, span)
    }

    fn has_custom_eq_rec(
        &mut self,
        ty: &HirType,
        seen: &mut HashSet<HirNominalId>,
        span: Span,
    ) -> bool {
        match ty {
            HirType::Nominal(nref) => {
                let stage2 = self.from_hir(ty);
                if self.tc.select_impl("Eq", &[stage2], span).is_some() {
                    return true;
                }
                if !seen.insert(nref.id) {
                    return false;
                }
                let kind = self.type_defs[nref.id.0 as usize].kind.clone();
                match kind {
                    HirTypeDefKind::Record { fields } => fields
                        .iter()
                        .any(|f| self.has_custom_eq_rec(&f.ty, seen, span)),
                    HirTypeDefKind::Newtype { inner } => {
                        self.has_custom_eq_rec(&inner, seen, span)
                    }
                    HirTypeDefKind::Adt { arms } => arms
                        .values()
                        .flat_map(|ps| ps.iter())
                        .any(|p| self.has_custom_eq_rec(p, seen, span)),
                }
            }
            HirType::Record(fields) => fields
                .iter()
                .any(|(_, fty)| self.has_custom_eq_rec(fty, seen, span)),
            HirType::Tuple(elems) => elems
                .iter()
                .any(|e| self.has_custom_eq_rec(e, seen, span)),
            HirType::Nullable(inner)
            | HirType::Array(inner, _)
            | HirType::DynArray(inner) => self.has_custom_eq_rec(inner, seen, span),
            HirType::Variant(arms) => arms
                .values()
                .flat_map(|ps| ps.iter())
                .any(|p| self.has_custom_eq_rec(p, seen, span)),
            _ => false,
        }
    }

    /// Lowers equality (`lhs == rhs`) for `ty`, dispatching `Eq::eq` on any nominal component
    /// that implements `Eq` (such as `Vec`, `Map`, or `Buffer`) while using raw `HirBinaryOp::Eq`
    /// on subtrees with no custom `Eq` implementation.
    fn emit_eq(
        &mut self,
        lhs: HirExpr,
        rhs: HirExpr,
        ty: &HirType,
        depth: usize,
        span: Span,
    ) -> HirExpr {
        if !self.has_custom_eq(ty, span) {
            return HirExpr {
                kind: HirExprKind::Binary {
                    op: HirBinaryOp::Eq,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                ty: HirType::Bool,
                span,
            };
        }
        match ty {
            HirType::Nominal(nref) => {
                let stage2 = self.from_hir(ty);
                if let Some(head) = self.tc.select_impl("Eq", &[stage2], span)
                    && let Some((&idx, _)) = self
                        .tc
                        .interfaces
                        .methods
                        .iter()
                        .find(|(_, m)| m.head == head && m.name == "eq")
                {
                    let (ps, ret, inst) = self.tc.instantiate_fn_scheme(idx, &[], span);
                    if ps.len() == 2 {
                        let t = self.from_hir(ty);
                        let _ = self.tc.unify_types(&t, &ps[0].1, span);
                        let _ = self.tc.unify_types(&t, &ps[1].1, span);
                        let _ = self.tc.unify_types(&ret, &Ty::bool(), span);
                    }
                    let sub = inst
                        .as_ref()
                        .map(|i| self.build_callee_subst(i, &MonoSubst::default(), span))
                        .unwrap_or_default();
                    let callee = self.enqueue_specialization(idx, sub, depth + 1);
                    self.edges.push((self.active, callee));
                    return HirExpr {
                        kind: HirExprKind::Call {
                            callee,
                            callee_name: "eq".to_string(),
                            args: vec![
                                HirCallArg {
                                    expr: lhs,
                                    mut_local: None,
                                },
                                HirCallArg {
                                    expr: rhs,
                                    mut_local: None,
                                },
                            ],
                        },
                        ty: HirType::Bool,
                        span,
                    };
                }
                let kind = self.type_defs[nref.id.0 as usize].kind.clone();
                match kind {
                    HirTypeDefKind::Record { fields } => {
                        let pairs: Vec<(String, HirType)> =
                            fields.into_iter().map(|f| (f.name, f.ty)).collect();
                        self.emit_record_eq(lhs, rhs, ty, &pairs, depth, span)
                    }
                    HirTypeDefKind::Newtype { inner } => {
                        let ul = HirExpr {
                            kind: HirExprKind::UnwrapNominal(Box::new(lhs)),
                            ty: inner.clone(),
                            span,
                        };
                        let ur = HirExpr {
                            kind: HirExprKind::UnwrapNominal(Box::new(rhs)),
                            ty: inner.clone(),
                            span,
                        };
                        self.emit_eq(ul, ur, &inner, depth, span)
                    }
                    HirTypeDefKind::Adt { arms } => {
                        let vty = HirType::Variant(arms.clone());
                        let ul = HirExpr {
                            kind: HirExprKind::UnwrapNominal(Box::new(lhs)),
                            ty: vty.clone(),
                            span,
                        };
                        let ur = HirExpr {
                            kind: HirExprKind::UnwrapNominal(Box::new(rhs)),
                            ty: vty.clone(),
                            span,
                        };
                        self.emit_variant_eq(ul, ur, &vty, &arms, depth, span)
                    }
                }
            }
            HirType::Record(fields) => {
                let pairs: Vec<(String, HirType)> = fields
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                self.emit_record_eq(lhs, rhs, ty, &pairs, depth, span)
            }
            HirType::Tuple(elems) => {
                let l_id = self.alloc_synth_local();
                let r_id = self.alloc_synth_local();
                let l_name = format!("__eq_l_{}", l_id.0);
                let r_name = format!("__eq_r_{}", r_id.0);
                let stmts = vec![
                    HirStmt::Let {
                        id: l_id,
                        name: l_name.clone(),
                        is_mut: false,
                        ty: ty.clone(),
                        value: lhs,
                        span,
                    },
                    HirStmt::Let {
                        id: r_id,
                        name: r_name.clone(),
                        is_mut: false,
                        ty: ty.clone(),
                        value: rhs,
                        span,
                    },
                ];
                let mut acc = HirExpr {
                    kind: HirExprKind::BoolLit(true),
                    ty: HirType::Bool,
                    span,
                };
                for (i, ety) in elems.iter().enumerate() {
                    let lf = HirExpr {
                        kind: HirExprKind::TupleIndex {
                            receiver: Box::new(HirExpr {
                                kind: HirExprKind::Local(l_id, l_name.clone()),
                                ty: ty.clone(),
                                span,
                            }),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    let rf = HirExpr {
                        kind: HirExprKind::TupleIndex {
                            receiver: Box::new(HirExpr {
                                kind: HirExprKind::Local(r_id, r_name.clone()),
                                ty: ty.clone(),
                                span,
                            }),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    let cmp = self.emit_eq(lf, rf, ety, depth, span);
                    acc = if i == 0 {
                        cmp
                    } else {
                        HirExpr {
                            kind: HirExprKind::Binary {
                                op: HirBinaryOp::And,
                                lhs: Box::new(acc),
                                rhs: Box::new(cmp),
                            },
                            ty: HirType::Bool,
                            span,
                        }
                    };
                }
                HirExpr {
                    kind: HirExprKind::Block(HirBlock {
                        stmts,
                        tail: Some(Box::new(acc)),
                        ty: HirType::Bool,
                        span,
                    }),
                    ty: HirType::Bool,
                    span,
                }
            }
            HirType::Nullable(inner) => {
                let l_id = self.alloc_synth_local();
                let r_id = self.alloc_synth_local();
                let l_name = format!("__eq_l_{}", l_id.0);
                let r_name = format!("__eq_r_{}", r_id.0);
                let l_var = HirExpr {
                    kind: HirExprKind::Local(l_id, l_name.clone()),
                    ty: ty.clone(),
                    span,
                };
                let r_var = HirExpr {
                    kind: HirExprKind::Local(r_id, r_name.clone()),
                    ty: ty.clone(),
                    span,
                };
                let l_is_null = HirExpr {
                    kind: HirExprKind::Binary {
                        op: HirBinaryOp::Eq,
                        lhs: Box::new(l_var.clone()),
                        rhs: Box::new(HirExpr {
                            kind: HirExprKind::NullLit,
                            ty: ty.clone(),
                            span,
                        }),
                    },
                    ty: HirType::Bool,
                    span,
                };
                let r_is_null = HirExpr {
                    kind: HirExprKind::Binary {
                        op: HirBinaryOp::Eq,
                        lhs: Box::new(r_var.clone()),
                        rhs: Box::new(HirExpr {
                            kind: HirExprKind::NullLit,
                            ty: ty.clone(),
                            span,
                        }),
                    },
                    ty: HirType::Bool,
                    span,
                };
                let both_present = self.emit_eq(
                    HirExpr {
                        kind: HirExprKind::UnwrapNullable(Box::new(l_var)),
                        ty: (**inner).clone(),
                        span,
                    },
                    HirExpr {
                        kind: HirExprKind::UnwrapNullable(Box::new(r_var)),
                        ty: (**inner).clone(),
                        span,
                    },
                    inner,
                    depth,
                    span,
                );
                let tail = HirExpr {
                    kind: HirExprKind::If {
                        cond: Box::new(l_is_null),
                        then_block: HirBlock {
                            stmts: Vec::new(),
                            tail: Some(Box::new(r_is_null.clone())),
                            ty: HirType::Bool,
                            span,
                        },
                        else_branch: Some(Box::new(HirExpr {
                            kind: HirExprKind::If {
                                cond: Box::new(r_is_null),
                                then_block: HirBlock {
                                    stmts: Vec::new(),
                                    tail: Some(Box::new(HirExpr {
                                        kind: HirExprKind::BoolLit(false),
                                        ty: HirType::Bool,
                                        span,
                                    })),
                                    ty: HirType::Bool,
                                    span,
                                },
                                else_branch: Some(Box::new(both_present)),
                            },
                            ty: HirType::Bool,
                            span,
                        })),
                    },
                    ty: HirType::Bool,
                    span,
                };
                HirExpr {
                    kind: HirExprKind::Block(HirBlock {
                        stmts: vec![
                            HirStmt::Let {
                                id: l_id,
                                name: l_name,
                                is_mut: false,
                                ty: ty.clone(),
                                value: lhs,
                                span,
                            },
                            HirStmt::Let {
                                id: r_id,
                                name: r_name,
                                is_mut: false,
                                ty: ty.clone(),
                                value: rhs,
                                span,
                            },
                        ],
                        tail: Some(Box::new(tail)),
                        ty: HirType::Bool,
                        span,
                    }),
                    ty: HirType::Bool,
                    span,
                }
            }
            HirType::Array(elem, _) | HirType::DynArray(elem) => {
                let l_id = self.alloc_synth_local();
                let r_id = self.alloc_synth_local();
                let n_id = self.alloc_synth_local();
                let i_id = self.alloc_synth_local();
                let eq_id = self.alloc_synth_local();
                let l_name = format!("__eq_l_{}", l_id.0);
                let r_name = format!("__eq_r_{}", r_id.0);
                let n_name = format!("__eq_n_{}", n_id.0);
                let i_name = format!("__eq_i_{}", i_id.0);
                let eq_name = format!("__eq_ok_{}", eq_id.0);
                let usize_ty = HirType::Int(IntKind::Usize);
                let len_of = |id: LocalId, name: &str| match ty {
                    HirType::Array(_, n) => HirExpr {
                        kind: HirExprKind::IntLit(*n as i128),
                        ty: usize_ty.clone(),
                        span,
                    },
                    HirType::DynArray(_) => HirExpr {
                        kind: HirExprKind::MethodCall {
                            receiver: Box::new(HirExpr {
                                kind: HirExprKind::Local(id, name.to_string()),
                                ty: ty.clone(),
                                span,
                            }),
                            op: ReadMethodOp::DynArrayLen,
                            args: Vec::new(),
                        },
                        ty: usize_ty.clone(),
                        span,
                    },
                    _ => unreachable!(),
                };
                let l_len = len_of(l_id, &l_name);
                let r_len = len_of(r_id, &r_name);
                let elem_eq = self.emit_eq(
                    HirExpr {
                        kind: HirExprKind::Index {
                            receiver: Box::new(HirExpr {
                                kind: HirExprKind::Local(l_id, l_name.clone()),
                                ty: ty.clone(),
                                span,
                            }),
                            index: Box::new(HirExpr {
                                kind: HirExprKind::Local(i_id, i_name.clone()),
                                ty: usize_ty.clone(),
                                span,
                            }),
                        },
                        ty: (**elem).clone(),
                        span,
                    },
                    HirExpr {
                        kind: HirExprKind::Index {
                            receiver: Box::new(HirExpr {
                                kind: HirExprKind::Local(r_id, r_name.clone()),
                                ty: ty.clone(),
                                span,
                            }),
                            index: Box::new(HirExpr {
                                kind: HirExprKind::Local(i_id, i_name.clone()),
                                ty: usize_ty.clone(),
                                span,
                            }),
                        },
                        ty: (**elem).clone(),
                        span,
                    },
                    elem,
                    depth,
                    span,
                );
                let loop_cond = HirExpr {
                    kind: HirExprKind::Binary {
                        op: HirBinaryOp::And,
                        lhs: Box::new(HirExpr {
                            kind: HirExprKind::Local(eq_id, eq_name.clone()),
                            ty: HirType::Bool,
                            span,
                        }),
                        rhs: Box::new(HirExpr {
                            kind: HirExprKind::Binary {
                                op: HirBinaryOp::Lt,
                                lhs: Box::new(HirExpr {
                                    kind: HirExprKind::Local(i_id, i_name.clone()),
                                    ty: usize_ty.clone(),
                                    span,
                                }),
                                rhs: Box::new(HirExpr {
                                    kind: HirExprKind::Local(n_id, n_name.clone()),
                                    ty: usize_ty.clone(),
                                    span,
                                }),
                            },
                            ty: HirType::Bool,
                            span,
                        }),
                    },
                    ty: HirType::Bool,
                    span,
                };
                let loop_body = HirBlock {
                    stmts: vec![
                        HirStmt::Assign {
                            id: eq_id,
                            name: eq_name.clone(),
                            value: elem_eq,
                            span,
                        },
                        HirStmt::Assign {
                            id: i_id,
                            name: i_name.clone(),
                            value: HirExpr {
                                kind: HirExprKind::Binary {
                                    op: HirBinaryOp::Add,
                                    lhs: Box::new(HirExpr {
                                        kind: HirExprKind::Local(i_id, i_name.clone()),
                                        ty: usize_ty.clone(),
                                        span,
                                    }),
                                    rhs: Box::new(HirExpr {
                                        kind: HirExprKind::IntLit(1),
                                        ty: usize_ty.clone(),
                                        span,
                                    }),
                                },
                                ty: usize_ty.clone(),
                                span,
                            },
                            span,
                        },
                    ],
                    tail: None,
                    ty: HirType::Unit,
                    span,
                };
                HirExpr {
                    kind: HirExprKind::Block(HirBlock {
                        stmts: vec![
                            HirStmt::Let {
                                id: l_id,
                                name: l_name,
                                is_mut: false,
                                ty: ty.clone(),
                                value: lhs,
                                span,
                            },
                            HirStmt::Let {
                                id: r_id,
                                name: r_name,
                                is_mut: false,
                                ty: ty.clone(),
                                value: rhs,
                                span,
                            },
                            HirStmt::Let {
                                id: n_id,
                                name: n_name.clone(),
                                is_mut: false,
                                ty: usize_ty.clone(),
                                value: l_len,
                                span,
                            },
                            HirStmt::Let {
                                id: eq_id,
                                name: eq_name.clone(),
                                is_mut: true,
                                ty: HirType::Bool,
                                value: HirExpr {
                                    kind: HirExprKind::Binary {
                                        op: HirBinaryOp::Eq,
                                        lhs: Box::new(HirExpr {
                                            kind: HirExprKind::Local(n_id, n_name),
                                            ty: usize_ty.clone(),
                                            span,
                                        }),
                                        rhs: Box::new(r_len),
                                    },
                                    ty: HirType::Bool,
                                    span,
                                },
                                span,
                            },
                            HirStmt::Let {
                                id: i_id,
                                name: i_name,
                                is_mut: true,
                                ty: usize_ty,
                                value: HirExpr {
                                    kind: HirExprKind::IntLit(0),
                                    ty: HirType::Int(IntKind::Usize),
                                    span,
                                },
                                span,
                            },
                            HirStmt::While {
                                cond: loop_cond,
                                body: loop_body,
                                span,
                            },
                        ],
                        tail: Some(Box::new(HirExpr {
                            kind: HirExprKind::Local(eq_id, eq_name),
                            ty: HirType::Bool,
                            span,
                        })),
                        ty: HirType::Bool,
                        span,
                    }),
                    ty: HirType::Bool,
                    span,
                }
            }
            HirType::Variant(arms) => self.emit_variant_eq(lhs, rhs, ty, arms, depth, span),
            _ => HirExpr {
                kind: HirExprKind::Binary {
                    op: HirBinaryOp::Eq,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                ty: HirType::Bool,
                span,
            },
        }
    }

    fn emit_record_eq(
        &mut self,
        lhs: HirExpr,
        rhs: HirExpr,
        ty: &HirType,
        fields: &[(String, HirType)],
        depth: usize,
        span: Span,
    ) -> HirExpr {
        let l_id = self.alloc_synth_local();
        let r_id = self.alloc_synth_local();
        let l_name = format!("__eq_l_{}", l_id.0);
        let r_name = format!("__eq_r_{}", r_id.0);
        let stmts = vec![
            HirStmt::Let {
                id: l_id,
                name: l_name.clone(),
                is_mut: false,
                ty: ty.clone(),
                value: lhs,
                span,
            },
            HirStmt::Let {
                id: r_id,
                name: r_name.clone(),
                is_mut: false,
                ty: ty.clone(),
                value: rhs,
                span,
            },
        ];
        let mut acc = HirExpr {
            kind: HirExprKind::BoolLit(true),
            ty: HirType::Bool,
            span,
        };
        for (i, (fname, fty)) in fields.iter().enumerate() {
            let lf = HirExpr {
                kind: HirExprKind::FieldAccess {
                    receiver: Box::new(HirExpr {
                        kind: HirExprKind::Local(l_id, l_name.clone()),
                        ty: ty.clone(),
                        span,
                    }),
                    field: fname.clone(),
                    field_index: i,
                },
                ty: fty.clone(),
                span,
            };
            let rf = HirExpr {
                kind: HirExprKind::FieldAccess {
                    receiver: Box::new(HirExpr {
                        kind: HirExprKind::Local(r_id, r_name.clone()),
                        ty: ty.clone(),
                        span,
                    }),
                    field: fname.clone(),
                    field_index: i,
                },
                ty: fty.clone(),
                span,
            };
            let cmp = self.emit_eq(lf, rf, fty, depth, span);
            acc = if i == 0 {
                cmp
            } else {
                HirExpr {
                    kind: HirExprKind::Binary {
                        op: HirBinaryOp::And,
                        lhs: Box::new(acc),
                        rhs: Box::new(cmp),
                    },
                    ty: HirType::Bool,
                    span,
                }
            };
        }
        HirExpr {
            kind: HirExprKind::Block(HirBlock {
                stmts,
                tail: Some(Box::new(acc)),
                ty: HirType::Bool,
                span,
            }),
            ty: HirType::Bool,
            span,
        }
    }

    fn emit_variant_eq(
        &mut self,
        lhs: HirExpr,
        rhs: HirExpr,
        vty: &HirType,
        arms: &BTreeMap<String, Vec<HirType>>,
        depth: usize,
        span: Span,
    ) -> HirExpr {
        let r_id = self.alloc_synth_local();
        let r_name = format!("__eq_r_{}", r_id.0);
        let mut outer_arms = Vec::with_capacity(arms.len());
        for (tag, payload_tys) in arms {
            let mut l_bindings = Vec::with_capacity(payload_tys.len());
            let mut l_pats = Vec::with_capacity(payload_tys.len());
            let mut r_bindings = Vec::with_capacity(payload_tys.len());
            let mut r_pats = Vec::with_capacity(payload_tys.len());
            for pty in payload_tys {
                let lid = self.alloc_synth_local();
                let lname = format!("__eq_lp_{}", lid.0);
                l_bindings.push((lid, lname.clone(), pty.clone()));
                l_pats.push(HirPattern {
                    kind: HirPatternKind::Binding {
                        id: lid,
                        name: lname,
                        is_mut: false,
                        narrow_to: None,
                    },
                    ty: pty.clone(),
                    span,
                });
                let rid = self.alloc_synth_local();
                let rname = format!("__eq_rp_{}", rid.0);
                r_bindings.push((rid, rname.clone(), pty.clone()));
                r_pats.push(HirPattern {
                    kind: HirPatternKind::Binding {
                        id: rid,
                        name: rname,
                        is_mut: false,
                        narrow_to: None,
                    },
                    ty: pty.clone(),
                    span,
                });
            }
            let mut body_eq = HirExpr {
                kind: HirExprKind::BoolLit(true),
                ty: HirType::Bool,
                span,
            };
            for (i, ((lid, lname, pty), (rid, rname, _))) in
                l_bindings.into_iter().zip(r_bindings).enumerate()
            {
                let cmp = self.emit_eq(
                    HirExpr {
                        kind: HirExprKind::Local(lid, lname),
                        ty: pty.clone(),
                        span,
                    },
                    HirExpr {
                        kind: HirExprKind::Local(rid, rname),
                        ty: pty.clone(),
                        span,
                    },
                    &pty,
                    depth,
                    span,
                );
                body_eq = if i == 0 {
                    cmp
                } else {
                    HirExpr {
                        kind: HirExprKind::Binary {
                            op: HirBinaryOp::And,
                            lhs: Box::new(body_eq),
                            rhs: Box::new(cmp),
                        },
                        ty: HirType::Bool,
                        span,
                    }
                };
            }
            let inner_match = HirExpr {
                kind: HirExprKind::Match {
                    scrutinee: Box::new(HirExpr {
                        kind: HirExprKind::Local(r_id, r_name.clone()),
                        ty: vty.clone(),
                        span,
                    }),
                    arms: vec![
                        HirMatchArm {
                            pattern: HirPattern {
                                kind: HirPatternKind::Tag {
                                    tag: tag.clone(),
                                    args: r_pats,
                                },
                                ty: vty.clone(),
                                span,
                            },
                            guard: None,
                            body: body_eq,
                        },
                        HirMatchArm {
                            pattern: HirPattern {
                                kind: HirPatternKind::Wildcard,
                                ty: vty.clone(),
                                span,
                            },
                            guard: None,
                            body: HirExpr {
                                kind: HirExprKind::BoolLit(false),
                                ty: HirType::Bool,
                                span,
                            },
                        },
                    ],
                },
                ty: HirType::Bool,
                span,
            };
            outer_arms.push(HirMatchArm {
                pattern: HirPattern {
                    kind: HirPatternKind::Tag {
                        tag: tag.clone(),
                        args: l_pats,
                    },
                    ty: vty.clone(),
                    span,
                },
                guard: None,
                body: inner_match,
            });
        }
        HirExpr {
            kind: HirExprKind::Block(HirBlock {
                stmts: vec![HirStmt::Let {
                    id: r_id,
                    name: r_name,
                    is_mut: false,
                    ty: vty.clone(),
                    value: rhs,
                    span,
                }],
                tail: Some(Box::new(HirExpr {
                    kind: HirExprKind::Match {
                        scrutinee: Box::new(lhs),
                        arms: outer_arms,
                    },
                    ty: HirType::Bool,
                    span,
                })),
                ty: HirType::Bool,
                span,
            }),
            ty: HirType::Bool,
            span,
        }
    }

    /// Translates a call site's [`CallInst`] scheme-variable mappings into a concrete
    /// [`MonoSubst`] for the callee by resolving each binding under `caller_subst`.
    ///
    /// Scheme variable keys are canonicalized through `self.tc.subst` so that pre-generalized
    /// functions (such as interface `impl` methods checked in the same SCC as a caller) still
    /// match if their body unified the original scheme variable with a fresh variable that
    /// became the union-find root.
    fn build_callee_subst(
        &mut self,
        inst: &CallInst,
        caller_subst: &MonoSubst,
        span: Span,
    ) -> MonoSubst {
        let mut out = MonoSubst::default();
        for (scheme_var, inst_ty) in &inst.type_vars {
            let concrete = self.finalize_ty(inst_ty, caller_subst, span);
            let key = match self.tc.subst.resolve(&Ty::Var(*scheme_var)) {
                Ty::Var(root) => root,
                _ => *scheme_var,
            };
            out.type_vars.insert(key, concrete);
        }
        for (scheme_cvar, inst_dim) in &inst.const_vars {
            let concrete = self.eval_const_dim(inst_dim, caller_subst, span);
            let key = match self
                .tc
                .subst
                .resolve_const_dim_lossy(&ConstDim::Var(*scheme_cvar))
            {
                ConstDim::Var(root) => root,
                _ => *scheme_cvar,
            };
            out.const_vars.insert(key, concrete);
        }
        for (scheme_rr, inst_rr) in &inst.record_rows {
            let concrete = self.resolve_mono_record_row(*inst_rr, caller_subst, span);
            let key = self.tc.subst.find_record_row(*scheme_rr);
            out.record_rows.insert(key, concrete);
        }
        for (scheme_vr, inst_vr) in &inst.variant_rows {
            let concrete = self.resolve_mono_variant_row(*inst_vr, caller_subst, span);
            let key = self.tc.subst.find_variant_row(*scheme_vr);
            out.variant_rows.insert(key, concrete);
        }
        out
    }
}

/// Recursively remaps every [`FnId`] inside `block` using `map` after declaration-order
/// compaction in [`Monomorphizer::run`].
fn remap_fn_ids_in_block(block: &mut HirBlock, map: &HashMap<FnId, FnId>) {
    for s in &mut block.stmts {
        remap_fn_ids_in_stmt(s, map);
    }
    if let Some(t) = &mut block.tail {
        remap_fn_ids_in_expr(t, map);
    }
}

/// Recursively remaps every [`FnId`] referenced within a single [`HirStmt`].
fn remap_fn_ids_in_stmt(stmt: &mut HirStmt, map: &HashMap<FnId, FnId>) {
    match stmt {
        HirStmt::Let { value, .. }
        | HirStmt::LetPat { value, .. }
        | HirStmt::Assign { value, .. } => remap_fn_ids_in_expr(value, map),
        HirStmt::FieldAssign { path, value, .. } => {
            for step in path {
                if let HirFieldStep::Index { index, .. } = step {
                    remap_fn_ids_in_expr(index, map);
                }
            }
            remap_fn_ids_in_expr(value, map);
        }
        HirStmt::IndexAssign { index, value, .. } => {
            remap_fn_ids_in_expr(index, map);
            remap_fn_ids_in_expr(value, map);
        }
        HirStmt::While { cond, body, .. } => {
            remap_fn_ids_in_expr(cond, map);
            remap_fn_ids_in_block(body, map);
        }
        HirStmt::WhileLet {
            scrutinee, body, ..
        } => {
            remap_fn_ids_in_expr(scrutinee, map);
            remap_fn_ids_in_block(body, map);
        }
        HirStmt::ForRange {
            start, end, body, ..
        } => {
            remap_fn_ids_in_expr(start, map);
            remap_fn_ids_in_expr(end, map);
            remap_fn_ids_in_block(body, map);
        }
        HirStmt::ForCollection { iter, body, .. } => {
            remap_fn_ids_in_expr(iter, map);
            remap_fn_ids_in_block(body, map);
        }
        HirStmt::Expr(e) => remap_fn_ids_in_expr(e, map),
    }
}

/// Recursively remaps every [`FnId`] embedded in `expr` (direct calls, closures, vtable
/// entries, and `FnValue` references) and its subexpressions.
fn remap_fn_ids_in_expr(expr: &mut HirExpr, map: &HashMap<FnId, FnId>) {
    match &mut expr.kind {
        HirExprKind::Call { callee, args, .. } => {
            if let Some(&new_id) = map.get(callee) {
                *callee = new_id;
            }
            for a in args {
                remap_fn_ids_in_expr(&mut a.expr, map);
            }
        }
        HirExprKind::MakeClosure {
            fn_id,
            captures,
            vtable,
        } => {
            if let Some((_, fs)) = vtable {
                for f in fs {
                    if let Some(&id) = map.get(f) {
                        *f = id;
                    }
                }
            }
            if let Some(&new_id) = map.get(fn_id) {
                *fn_id = new_id;
            }
            for c in captures {
                remap_fn_ids_in_expr(c, map);
            }
        }
        HirExprKind::FnValue { fn_id, .. } => {
            if let Some(&new_id) = map.get(fn_id) {
                *fn_id = new_id;
            }
        }
        HirExprKind::MakeArrayRepeat { elem, .. } => remap_fn_ids_in_expr(elem, map),
        HirExprKind::CallIndirect { callee, args, .. } => {
            remap_fn_ids_in_expr(callee, map);
            for a in args {
                remap_fn_ids_in_expr(a, map);
            }
        }
        HirExprKind::CollectionMap { receiver, func }
        | HirExprKind::CollectionFilter { receiver, func } => {
            remap_fn_ids_in_expr(receiver, map);
            remap_fn_ids_in_expr(func, map);
        }
        HirExprKind::CollectionFold {
            receiver,
            init,
            func,
        } => {
            remap_fn_ids_in_expr(receiver, map);
            remap_fn_ids_in_expr(init, map);
            remap_fn_ids_in_expr(func, map);
        }
        HirExprKind::MakeSome(x)
        | HirExprKind::UnwrapNullable(x)
        | HirExprKind::WidenVariant { expr: x }
        | HirExprKind::ToStr(x)
        | HirExprKind::Hash(x)
        | HirExprKind::FieldAccess { receiver: x, .. }
        | HirExprKind::TupleIndex { receiver: x, .. }
        | HirExprKind::WrapNominal(x)
        | HirExprKind::UnwrapNominal(x)
        | HirExprKind::Try { scrutinee: x, .. }
        | HirExprKind::TestingFail { msg: x }
        | HirExprKind::TestingExpectExit {
            expected_code: x, ..
        }
        | HirExprKind::Unary { expr: x, .. }
        | HirExprKind::Widen { expr: x, .. }
        | HirExprKind::TruncCast { expr: x, .. }
        | HirExprKind::TryCast { expr: x, .. } => remap_fn_ids_in_expr(x, map),
        HirExprKind::OptChain {
            scrutinee,
            some_expr,
            ..
        } => {
            remap_fn_ids_in_expr(scrutinee, map);
            remap_fn_ids_in_expr(some_expr, map);
        }
        HirExprKind::Coalesce { lhs, rhs }
        | HirExprKind::StrConcat { lhs, rhs }
        | HirExprKind::Binary { lhs, rhs, .. }
        | HirExprKind::Index {
            receiver: lhs,
            index: rhs,
        }
        | HirExprKind::TestingAssertEq {
            actual: lhs,
            expected: rhs,
            ..
        } => {
            remap_fn_ids_in_expr(lhs, map);
            remap_fn_ids_in_expr(rhs, map);
        }
        HirExprKind::MakeRange { start, end, .. } => {
            if let Some(s) = start {
                remap_fn_ids_in_expr(s, map);
            }
            if let Some(e) = end {
                remap_fn_ids_in_expr(e, map);
            }
        }
        HirExprKind::MakeVariant { payloads, .. }
        | HirExprKind::MakeTuple(payloads)
        | HirExprKind::MakeArray(payloads)
        | HirExprKind::CtorCall { args: payloads, .. }
        | HirExprKind::CallIntrinsic { args: payloads, .. } => {
            for p in payloads {
                remap_fn_ids_in_expr(p, map);
            }
        }
        HirExprKind::MutMethodCall { place, args, .. } => {
            if let Some(p) = place {
                remap_fn_ids_in_expr(p, map);
            }
            for a in args {
                remap_fn_ids_in_expr(a, map);
            }
        }
        HirExprKind::MakeRecord { fields } => {
            for (_, v) in fields {
                remap_fn_ids_in_expr(v, map);
            }
        }
        HirExprKind::RecordUpdate { base, updates } => {
            remap_fn_ids_in_expr(base, map);
            for (_, _, v) in updates {
                remap_fn_ids_in_expr(v, map);
            }
        }
        HirExprKind::MethodCall { receiver, args, .. } => {
            remap_fn_ids_in_expr(receiver, map);
            for a in args {
                remap_fn_ids_in_expr(a, map);
            }
        }
        HirExprKind::TestingAssert { cond, msg } => {
            remap_fn_ids_in_expr(cond, map);
            if let Some(m) = msg {
                remap_fn_ids_in_expr(m, map);
            }
        }
        HirExprKind::TestingRcStats { body }
        | HirExprKind::TestingAssertNoLeaks { body }
        | HirExprKind::Block(body)
        | HirExprKind::Loop { body } => remap_fn_ids_in_block(body, map),
        HirExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            remap_fn_ids_in_expr(cond, map);
            remap_fn_ids_in_block(then_block, map);
            if let Some(el) = else_branch {
                remap_fn_ids_in_expr(el, map);
            }
        }
        HirExprKind::MatchChecked {
            scrutinee,
            ok_body,
            overflow_body,
            ..
        } => {
            remap_fn_ids_in_expr(scrutinee, map);
            remap_fn_ids_in_expr(ok_body, map);
            remap_fn_ids_in_expr(overflow_body, map);
        }
        HirExprKind::MatchVariant {
            scrutinee,
            arms,
            default_arm,
        } => {
            remap_fn_ids_in_expr(scrutinee, map);
            for arm in arms {
                remap_fn_ids_in_expr(&mut arm.body, map);
            }
            if let Some((_, body)) = default_arm {
                remap_fn_ids_in_expr(body, map);
            }
        }
        HirExprKind::MatchNullable {
            scrutinee,
            null_body,
            some_body,
            ..
        } => {
            remap_fn_ids_in_expr(scrutinee, map);
            remap_fn_ids_in_expr(null_body, map);
            remap_fn_ids_in_expr(some_body, map);
        }
        HirExprKind::Match { scrutinee, arms } => {
            remap_fn_ids_in_expr(scrutinee, map);
            for arm in arms {
                if let Some(g) = &mut arm.guard {
                    remap_fn_ids_in_expr(g, map);
                }
                remap_fn_ids_in_expr(&mut arm.body, map);
            }
        }
        HirExprKind::MatchScalar {
            scrutinee,
            arms,
            default_arm,
        } => {
            remap_fn_ids_in_expr(scrutinee, map);
            for arm in arms {
                remap_fn_ids_in_expr(&mut arm.literal, map);
                remap_fn_ids_in_expr(&mut arm.body, map);
            }
            if let Some((_, body)) = default_arm {
                remap_fn_ids_in_expr(body, map);
            }
        }
        HirExprKind::Break { value } | HirExprKind::Return { value } => {
            if let Some(v) = value {
                remap_fn_ids_in_expr(v, map);
            }
        }
        _ => {}
    }
}

/// Returns `true` if `ty` fits within both the remaining structural nesting `depth`
/// and total node budget `remaining`.
///
/// Tracks the two budgets independently so wide shallow records do not trip the depth
/// check while exponentially branching recursive types still trigger `E_POLY_RECURSION`.
fn within_type_budget(ty: &HirType, depth: usize, remaining: &mut usize) -> bool {
    if depth == 0 || *remaining == 0 {
        return false;
    }
    *remaining -= 1;
    let mut visit = |child: &HirType| within_type_budget(child, depth - 1, remaining);
    match ty {
        HirType::Tuple(items) => items.iter().all(visit),
        HirType::Array(e, _)
        | HirType::DynArray(e)
        | HirType::Weak(e)
        | HirType::RawVal(e)
        | HirType::Nullable(e)
        | HirType::CheckedOverflow(e) => visit(e),
        HirType::Handle(_, k, v) => visit(k) && visit(v),
        HirType::Record(fields) => fields.values().all(visit),
        HirType::Variant(arms) => arms.values().flatten().all(visit),
        HirType::Fn { params, ret } => params.iter().all(&mut visit) && visit(ret),
        _ => true,
    }
}
