//! HIR -> Stage 4 Perceus SSA Block-Parameter IR lowering (`pre-rc`).
//!
//! This module translates monomorphized Stage 3 Typed HIR ([`HirProgram`]) into the
//! initial Stage 4 Perceus SSA IR ([`IrModule`]) prior to borrow inference (`borrow`),
//! reference-count insertion (`rc`), and FBIP reuse optimization (`fbip`).
//!
//! # Guarantees
//! - Strictly left-to-right operand and argument evaluation order (`LANGUAGE.md §2.2`).
//! - Short-circuiting `and` / `or`, optional chaining (`?.`), and null-coalescing (`??`)
//!   via explicit CFG `br_if` branches.
//! - Pure SSA construction for `mut` bindings using explicit typed block parameters at
//!   `if`/`match` merges, `or`-pattern joins, and loop headers (zero PHI nodes).
//! - Multi-value Cranelift returns for in-out `mut` function parameters (`LANGUAGE.md §3.6 & §8.4`).
//! - Overflow-safe inclusive `for i in a..=b` loops and CoW snapshot `for x in vec/bytes` loops.
//! - FBIP-friendly field ordering for record updates and direct nominal ADT construction/matching.
//! - Safe place splitting/restoring for mutable calls into nested record, tuple, and `Vec` slots.
//!
//! # Key Entry Points
//! - [`lower_program_pre_rc`]: Lowers an entire [`HirProgram`] into an [`IrModule`].
//! - [`lower_type_def`] and [`lower_type`]: Translate HIR type definitions and types into IR equivalents.
//! - [`LowerOptions`]: Controls lowering flags such as checked vs. wrapping integer overflow.

use crate::ir::*;
use bf_hir::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Options controlling IR lowering (e.g., checked vs. wrapping integer arithmetic).
#[derive(Debug, Clone, Copy)]
pub struct LowerOptions {
    /// When `true`, arithmetic ops and unary negation emit checked overflow instructions;
    /// when `false`, they emit wrapping operations.
    pub checked_overflow: bool,
}

impl Default for LowerOptions {
    fn default() -> Self {
        Self {
            checked_overflow: true,
        }
    }
}

/// Lowers a concrete, monomorphized Typed HIR program into Stage 4 `pre-rc` Perceus SSA IR.
///
/// Builds module-level type definitions, rodata constants, interned string/bytes tables,
/// lowered user functions, and lowered `expect_exit` test thunks. Every user function's
/// `mut` parameter types are precomputed before lowering bodies so direct call sites can
/// allocate matching `mut_outs` SSA return values regardless of declaration order.
///
/// # Arguments
/// * `hir` - Concrete Stage 3 Typed HIR program produced by `bf-types` and `bf-hir::layout`.
/// * `opts` - Lowering configuration controlling arithmetic overflow checks.
///
/// # Returns
/// A `pre-rc` [`IrModule`] ready for borrow inference, RC insertion, and FBIP optimization.
pub fn lower_program_pre_rc(hir: &HirProgram, opts: LowerOptions) -> IrModule {
    let type_defs: Vec<IrTypeDef> = hir.type_defs.iter().map(lower_type_def).collect();
    let const_table: Vec<IrConstEntry> = hir
        .rodata_consts
        .iter()
        .map(|c| IrConstEntry {
            name: c.name.clone(),
            ty: lower_type(&c.ty),
            val: c.val.clone(),
        })
        .collect();
    let mut string_table = Vec::new();
    let mut string_intern: HashMap<String, StringId> = HashMap::new();
    let mut bytes_table = Vec::new();
    let mut bytes_intern: HashMap<Vec<u8>, BytesId> = HashMap::new();
    let mut functions = Vec::with_capacity(hir.functions.len() + hir.expect_exit_thunks.len());

    // Precompute every user function's `mut` parameter types so calls can allocate
    // matching `mut_outs` SSA return values even for forward/mutual references.
    let fn_mut_param_tys: Vec<Vec<IrType>> = hir
        .functions
        .iter()
        .map(|f| {
            f.params
                .iter()
                .filter(|p| p.is_mut)
                .map(|p| lower_type(&p.ty))
                .collect()
        })
        .collect();

    for f in &hir.functions {
        let ir_fn = lower_function(
            f,
            &type_defs,
            &fn_mut_param_tys,
            &mut string_table,
            &mut string_intern,
            &mut bytes_table,
            &mut bytes_intern,
            opts,
        );
        functions.push(ir_fn);
    }

    // `expect_exit` thunks are appended after user functions and tracked separately by index.
    let mut expect_exit_thunks = Vec::with_capacity(hir.expect_exit_thunks.len());
    for t in &hir.expect_exit_thunks {
        let idx = functions.len();
        let ir_fn = lower_function(
            t,
            &type_defs,
            &fn_mut_param_tys,
            &mut string_table,
            &mut string_intern,
            &mut bytes_table,
            &mut bytes_intern,
            opts,
        );
        functions.push(ir_fn);
        expect_exit_thunks.push(idx);
    }

    IrModule {
        type_defs,
        const_table,
        functions,
        main_fn: hir.main_fn.map(|id| id.0 as usize),
        expect_exit_thunks,
        string_table,
        bytes_table,
    }
}

/// Translates a nominal [`HirTypeDef`] and its precomputed layout metadata into an [`IrTypeDef`].
///
/// Preserves all layout flags (`is_boxed`, `has_rc`, `uses_null_niche`, sizes, alignments,
/// and offsets) computed during HIR layout finalization while recursively lowering field,
/// arm payload, and newtype inner types.
pub fn lower_type_def(def: &HirTypeDef) -> IrTypeDef {
    let kind = match &def.kind {
        HirTypeDefKind::Record { fields } => IrTypeDefKind::Record {
            fields: fields
                .iter()
                .map(|f| IrRecordField {
                    name: f.name.clone(),
                    ty: lower_type(&f.ty),
                    offset: f.offset,
                })
                .collect(),
        },
        HirTypeDefKind::Adt { arms } => IrTypeDefKind::Adt {
            arms: arms
                .iter()
                .map(|(k, ps)| (k.clone(), ps.iter().map(lower_type).collect()))
                .collect(),
        },
        HirTypeDefKind::Newtype { inner } => IrTypeDefKind::Newtype {
            inner: lower_type(inner),
        },
    };
    IrTypeDef {
        repr_c: def.repr_c,
        id: def.id,
        module: def.module.clone(),
        name: def.name.clone(),
        is_opaque: def.is_opaque,
        is_recursive: def.is_recursive,
        is_boxed: def.is_boxed,
        has_rc: def.has_rc,
        uses_null_niche: def.uses_null_niche,
        size: def.size,
        align: def.align,
        alloc_size: def.alloc_size,
        payload_offset: def.payload_offset,
        kind,
    }
}

/// Converts a concrete Stage 3 [`HirType`] into its Stage 4 [`IrType`] representation.
///
/// This is a structural 1:1 translation preserving nominal references, variant/record
/// deterministic `BTreeMap` ordering, and function signatures.
pub fn lower_type(ty: &HirType) -> IrType {
    match ty {
        HirType::Int(k) => IrType::Int(*k),
        HirType::Float(k) => IrType::Float(*k),
        HirType::Bool => IrType::Bool,
        HirType::RawPtr(n) => IrType::RawPtr(n.clone()),
        HirType::Char => IrType::Char,
        HirType::Str => IrType::Str,
        HirType::DynArray(elem) => IrType::DynArray(Box::new(lower_type(elem))),
        HirType::Handle(k, a, b) => {
            IrType::Handle(*k, Box::new(lower_type(a)), Box::new(lower_type(b)))
        }
        HirType::Weak(elem) => IrType::Weak(Box::new(lower_type(elem))),
        HirType::RawVal(elem) => IrType::RawVal(Box::new(lower_type(elem))),
        HirType::Nullable(inner) => IrType::Nullable(Box::new(lower_type(inner))),
        HirType::Range(kind, elem) => {
            IrType::Range(*kind, elem.as_ref().map(|e| Box::new(lower_type(e))))
        }
        HirType::RcStats => IrType::RcStats,
        HirType::Unit => IrType::Unit,
        HirType::Never => IrType::Never,
        HirType::CheckedOverflow(inner) => IrType::CheckedOverflow(Box::new(lower_type(inner))),
        HirType::Variant(arms) => {
            let mut m = BTreeMap::new();
            for (k, v) in arms {
                m.insert(k.clone(), v.iter().map(lower_type).collect());
            }
            IrType::Variant(m)
        }
        HirType::Record(fields) => {
            let mut m = BTreeMap::new();
            for (k, v) in fields {
                m.insert(k.clone(), lower_type(v));
            }
            IrType::Record(m)
        }
        HirType::Tuple(elems) => IrType::Tuple(elems.iter().map(lower_type).collect()),
        HirType::Array(elem, len) => IrType::Array(Box::new(lower_type(elem)), *len),
        HirType::Nominal(nref) => IrType::Nominal(*nref),
        HirType::Dyn(n) => IrType::Dyn(n.clone()),
        HirType::Fn { params, ret } => IrType::Fn {
            params: params.iter().map(lower_type).collect(),
            ret: Box::new(lower_type(ret)),
        },
    }
}

/// Active loop lowering context pushed onto [`FnBuilder::loops`] for `break`/`continue`.
///
/// Tracks the target blocks and the ordered list of outer locals mutated inside the loop
/// so jumps carry matching SSA block-parameter arguments.
struct LoopTarget {
    /// Block targeted by `continue` (loop header for `while`/`loop`, step block for `for`).
    continue_bb: BlockId,
    /// Block targeted by `break` and normal loop exit.
    break_bb: BlockId,
    /// Outer locals assigned anywhere in the loop, threaded as block params in this exact order.
    mutated_locals: Vec<LocalId>,
    /// Expression result type carried by `break <val>` (always `Unit` for statement loops).
    result_ty: IrType,
    /// Tracks whether any control-flow path reaches `break_bb` (used to detect diverging `loop`).
    exit_reached: bool,
}

/// A single access step along a lowered mutable place path.
enum Projection {
    /// Record field or tuple element projection `(container_ty, field_or_elem_index)`.
    Field(IrType, usize),
    /// Indexed container projection `(container_ty, index_val, index_ty, elem_ty)`.
    Index(IrType, ValueId, IrType, IrType),
}

/// Saved container frame produced by [`FnBuilder::split_place`] for rebuilding a mutated place.
enum Parent {
    /// Reconstructs a record or tuple by replacing field `index` in the saved sibling list.
    Product(IrType, usize, Vec<(ValueId, IrType)>),
    /// Reconstructs an indexed array container via `IndexWrite` (FBIP-lowered to `DropReuse` + `AllocReuseArray`).
    Index(ValueId, IrType, ValueId, IrType, IrType),
}

/// Stateful builder lowering a single [`HirFunction`] into Perceus SSA basic blocks.
///
/// Maintains the current insertion cursor, SSA local bindings (`env`), active loop stack,
/// closure capture metadata, and mutable references to module-wide interning tables.
struct FnBuilder<'a> {
    next_val: u32,
    blocks: Vec<IrBlock>,
    cur_bb: usize,
    terminated: bool,
    /// Maps each live HIR [`LocalId`] to its current SSA [`ValueId`] at the insertion point.
    env: HashMap<LocalId, ValueId>,
    local_tys: HashMap<LocalId, IrType>,
    /// Ordered list of in-out `mut` parameter locals returned via `mut_outs` on every `Return`.
    mut_param_locals: Vec<LocalId>,
    loops: Vec<LoopTarget>,
    fn_ret_ty: IrType,
    /// Leading `ClosureEnv` block parameter when lowering a closure body.
    closure_env_val: Option<ValueId>,
    capture_offsets: Vec<usize>,
    type_defs: &'a [IrTypeDef],
    fn_mut_param_tys: &'a [Vec<IrType>],
    string_table: &'a mut Vec<String>,
    string_intern: &'a mut HashMap<String, StringId>,
    bytes_table: &'a mut Vec<Vec<u8>>,
    bytes_intern: &'a mut HashMap<Vec<u8>, BytesId>,
    opts: LowerOptions,
}

/// Lowers a single [`HirFunction`] (user function or test thunk) into a `pre-rc` [`IrFunction`].
///
/// Initializes the entry block parameters (prepending a borrowed `ClosureEnv` parameter for
/// closures and shifting `mut_param_indices` accordingly), lowers the function body, emits an
/// implicit `Return` if the body falls through, and prunes unreachable blocks before returning.
#[allow(clippy::too_many_arguments)]
fn lower_function(
    f: &HirFunction,
    type_defs: &[IrTypeDef],
    fn_mut_param_tys: &[Vec<IrType>],
    string_table: &mut Vec<String>,
    string_intern: &mut HashMap<String, StringId>,
    bytes_table: &mut Vec<Vec<u8>>,
    bytes_intern: &mut HashMap<Vec<u8>, BytesId>,
    opts: LowerOptions,
) -> IrFunction {
    let ret_ty = lower_type(&f.ret_ty);
    let capture_tys: Vec<IrType> = f.capture_tys.iter().map(lower_type).collect();
    let (capture_offsets, _, _) = compute_closure_env_layout(&capture_tys);
    let mut mut_param_indices = Vec::new();
    let mut mut_param_locals = Vec::new();
    // Closures prepend the implicit environment pointer at parameter index 0.
    let param_offset = if f.is_closure { 1 } else { 0 };
    for (i, p) in f.params.iter().enumerate() {
        if p.is_mut {
            mut_param_indices.push(i + param_offset);
            mut_param_locals.push(p.id);
        }
    }

    let mut builder = FnBuilder {
        next_val: 0,
        blocks: Vec::new(),
        cur_bb: 0,
        terminated: false,
        env: HashMap::new(),
        local_tys: HashMap::new(),
        mut_param_locals,
        loops: Vec::new(),
        fn_ret_ty: ret_ty.clone(),
        closure_env_val: None,
        capture_offsets,
        type_defs,
        fn_mut_param_tys,
        string_table,
        string_intern,
        bytes_table,
        bytes_intern,
        opts,
    };

    let entry = builder.new_block();
    builder.cur_bb = entry.0 as usize;

    let mut ir_params = Vec::with_capacity(f.params.len() + param_offset);
    if f.is_closure {
        let env_v = builder.add_block_param(entry, IrType::ClosureEnv);
        builder.closure_env_val = Some(env_v);
        ir_params.push(IrParam {
            value: env_v,
            mode: ParamMode::Borrowed,
            is_mut: false,
            ty: IrType::ClosureEnv,
        });
    }
    for p in &f.params {
        let ty = lower_type(&p.ty);
        let v = builder.add_block_param(entry, ty.clone());
        builder.env.insert(p.id, v);
        builder.local_tys.insert(p.id, ty.clone());
        // In `pre-rc`, RC params start as `Owned` (later refined to `Borrowed` by borrow inference),
        // while non-RC scalar params start as `Borrowed`.
        let init_mode = if ty.is_rc() {
            ParamMode::Owned
        } else {
            ParamMode::Borrowed
        };
        ir_params.push(IrParam {
            value: v,
            mode: init_mode,
            is_mut: p.is_mut,
            ty,
        });
    }

    let body_val = builder.lower_block(&f.body);
    if !builder.terminated {
        let ret = if ret_ty == IrType::Unit {
            None
        } else {
            body_val
        };
        let mut_outs = builder.current_mut_outs();
        builder.terminate(IrTerminator::Return { val: ret, mut_outs });
    }

    let blocks = prune_and_renumber_blocks(builder.blocks);

    IrFunction {
        foreign: f.foreign.clone(),
        module: f.module.clone(),
        name: f.name.clone(),
        is_test: f.is_test,
        is_closure: f.is_closure,
        capture_tys,
        params: ir_params,
        mut_param_indices,
        ret_ty,
        is_effectful: f.is_effectful,
        effects: f.effects.clone(),
        blocks,
    }
}

impl<'a> FnBuilder<'a> {
    /// Allocates a new monotonically numbered SSA [`ValueId`] local to this function.
    fn fresh_val(&mut self) -> ValueId {
        let id = ValueId(self.next_val);
        self.next_val += 1;
        id
    }

    /// Appends a new empty basic block initialized with an `Unreachable` terminator.
    fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(IrBlock {
            id,
            params: Vec::new(),
            insts: Vec::new(),
            terminator: IrTerminator::Unreachable,
        });
        id
    }

    /// Appends a typed SSA block parameter to `bb` and returns its allocated [`ValueId`].
    fn add_block_param(&mut self, bb: BlockId, ty: IrType) -> ValueId {
        let v = self.fresh_val();
        self.blocks[bb.0 as usize].params.push((v, ty));
        v
    }

    /// Moves the insertion cursor to `bb` and clears the `terminated` flag for emitting into it.
    fn switch_to(&mut self, bb: BlockId) {
        self.cur_bb = bb.0 as usize;
        self.terminated = false;
    }

    /// Appends a single-result instruction to the current block and returns its destination value.
    fn emit(&mut self, inst: IrInst) -> ValueId {
        let dst = inst.defs()[0].0;
        self.blocks[self.cur_bb].insts.push(inst);
        dst
    }

    /// Appends an instruction directly to the current block without extracting a primary `dst`.
    ///
    /// Used for instructions with zero or multiple outputs (e.g., `Call`, `MutMethod`, `IndexWrite`).
    fn emit_raw(&mut self, inst: IrInst) {
        self.blocks[self.cur_bb].insts.push(inst);
    }

    /// Sets the current block's terminator if it has not already been terminated.
    fn terminate(&mut self, term: IrTerminator) {
        if !self.terminated {
            self.blocks[self.cur_bb].terminator = term;
            self.terminated = true;
        }
    }

    /// Collects the current SSA values for all in-out `mut` parameters in declaration order.
    fn current_mut_outs(&self) -> Vec<ValueId> {
        self.mut_param_locals
            .iter()
            .map(|id| self.env[id])
            .collect()
    }

    /// Interns a UTF-8 string literal in the module string table and returns its [`StringId`].
    fn intern_string(&mut self, s: &str) -> StringId {
        if let Some(&id) = self.string_intern.get(s) {
            return id;
        }
        let id = StringId(self.string_table.len() as u32);
        self.string_table.push(s.to_string());
        self.string_intern.insert(s.to_string(), id);
        id
    }

    /// Interns a byte slice literal in the module bytes table and returns its [`BytesId`].
    fn intern_bytes(&mut self, b: &[u8]) -> BytesId {
        if let Some(&id) = self.bytes_intern.get(b) {
            return id;
        }
        let id = BytesId(self.bytes_table.len() as u32);
        self.bytes_table.push(b.to_vec());
        self.bytes_intern.insert(b.to_vec(), id);
        id
    }

    /// Emits a `ConstUnit` placeholder value representing zero-sized `Unit` results or fields.
    fn emit_unit(&mut self) -> ValueId {
        let dst = self.fresh_val();
        self.emit(IrInst::ConstUnit { dst })
    }

    /// Emits either a heap-allocated `AllocBoxedRecord` or inline `MakeRecord` based on `ty`.
    fn emit_record_ctor(&mut self, ty: IrType, fields: Vec<(ValueId, IrType)>) -> ValueId {
        let dst = self.fresh_val();
        if ty.is_boxed() {
            self.emit(IrInst::AllocBoxedRecord { dst, ty, fields })
        } else {
            self.emit(IrInst::MakeRecord { dst, ty, fields })
        }
    }

    /// Emits either `AllocBoxedVariant` or inline `MakeVariant` based on whether `ty` is boxed.
    fn emit_variant_ctor(
        &mut self,
        ty: IrType,
        tag_idx: u8,
        payloads: Vec<(ValueId, IrType)>,
    ) -> ValueId {
        let dst = self.fresh_val();
        if ty.is_boxed() {
            self.emit(IrInst::AllocBoxedVariant {
                dst,
                ty,
                tag_idx,
                payloads,
            })
        } else {
            self.emit(IrInst::MakeVariant {
                dst,
                ty,
                tag_idx,
                payloads,
            })
        }
    }

    /// Returns the ordered field types for an anonymous `Record` or nominal record type.
    fn record_field_tys(&self, ty: &IrType) -> Vec<IrType> {
        match ty {
            IrType::Record(fields) => fields.values().cloned().collect(),
            IrType::Nominal(n) => match &self.type_defs[n.id.0 as usize].kind {
                IrTypeDefKind::Record { fields } => fields.iter().map(|f| f.ty.clone()).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Looks up the numeric discriminant tag index and payload types for `tag` on a `Variant`
    /// or nominal ADT type.
    fn variant_or_adt_arm_payloads(&self, ty: &IrType, tag: &str) -> Option<(u8, Vec<IrType>)> {
        let arms = match ty {
            IrType::Variant(arms) => arms,
            IrType::Nominal(n) => match &self.type_defs[n.id.0 as usize].kind {
                IrTypeDefKind::Adt { arms } => arms,
                _ => return None,
            },
            _ => return None,
        };
        for (idx, (k, ps)) in arms.iter().enumerate() {
            if k == tag {
                return Some((idx as u8, ps.clone()));
            }
        }
        None
    }

    /// Lowers a sequence of statements followed by an optional tail expression.
    ///
    /// Returns `None` if execution terminates early (e.g., `return`, `break`, `continue`, or
    /// diverging call), or `Some(unit)` when no tail expression is present.
    fn lower_block(&mut self, block: &HirBlock) -> Option<ValueId> {
        for stmt in &block.stmts {
            if self.terminated {
                return None;
            }
            self.lower_stmt(stmt);
        }
        if self.terminated {
            return None;
        }
        if let Some(tail) = &block.tail {
            self.lower_expr(tail)
        } else {
            Some(self.emit_unit())
        }
    }

    /// Lowers a single [`HirStmt`], updating `env` and emitting SSA blocks/instructions.
    ///
    /// Loops compute the set of outer locals assigned anywhere in their condition/body and
    /// thread them explicitly as typed block parameters through headers, step blocks, and exits.
    fn lower_stmt(&mut self, stmt: &HirStmt) {
        match stmt {
            HirStmt::Let {
                id, ty, value, ..
            } => {
                if let Some(v) = self.lower_expr(value) {
                    let ir_ty = lower_type(ty);
                    self.local_tys.insert(*id, ir_ty);
                    self.env.insert(*id, v);
                }
            }
            HirStmt::LetPat { pattern, value, .. } => {
                let val_ty = lower_type(&value.ty);
                if let Some(v) = self.lower_expr(value) {
                    let dead_fail = self.new_block();
                    self.lower_pattern(pattern, v, &val_ty, dead_fail);
                    // `dead_fail` remains terminated as `Unreachable` and is pruned if unused.
                }
            }
            HirStmt::Assign { id, value, .. } => {
                if let Some(v) = self.lower_expr(value) {
                    self.env.insert(*id, v);
                }
            }
            HirStmt::FieldAssign {
                target_id,
                path,
                value,
                ..
            } => {
                // Evaluate any index expressions in the place path strictly left-to-right before RHS.
                let mut step_indices: Vec<Option<(ValueId, IrType)>> =
                    Vec::with_capacity(path.len());
                for step in path {
                    if let HirFieldStep::Index { index, .. } = step {
                        let idx_ty = lower_type(&index.ty);
                        let Some(iv) = self.lower_expr(index) else {
                            return;
                        };
                        step_indices.push(Some((iv, idx_ty)));
                    } else {
                        step_indices.push(None);
                    }
                }
                let Some(leaf_v) = self.lower_expr(value) else {
                    return;
                };
                if path.is_empty() {
                    return;
                }
                let root_v = self.env[target_id];
                // Split up to the last indexed container before rebuilding.
                // Keep pure record updates in the FBIP-friendly constructor order.
                let split = path
                    .iter()
                    .rposition(|p| matches!(p, HirFieldStep::Index { .. }))
                    .unwrap_or(0);
                let steps = path[..split]
                    .iter()
                    .zip(&step_indices)
                    .map(|(s, iv)| match s {
                        HirFieldStep::Field {
                            container_ty,
                            index,
                            ..
                        }
                        | HirFieldStep::TupleIndex {
                            container_ty,
                            index,
                            ..
                        } => Projection::Field(lower_type(container_ty), *index),
                        HirFieldStep::Index {
                            container_ty,
                            elem_ty,
                            ..
                        } => {
                            let (i, t) = iv.clone().unwrap();
                            Projection::Index(lower_type(container_ty), i, t, lower_type(elem_ty))
                        }
                    })
                    .collect();
                let (container, parents) = self.split_place(root_v, steps);
                let child = self.rebuild_field_path(
                    container,
                    &path[split..],
                    &step_indices[split..],
                    leaf_v,
                );
                let rebuilt = self.restore_place(child, parents);
                self.env.insert(*target_id, rebuilt);
            }
            HirStmt::IndexAssign {
                target_id,
                target_ty,
                index,
                value,
                ..
            } => {
                let recv_ty = lower_type(target_ty);
                let idx_ty = lower_type(&index.ty);
                let val_ty = lower_type(&value.ty);
                let Some(idx_v) = self.lower_expr(index) else {
                    return;
                };
                let Some(val_v) = self.lower_expr(value) else {
                    return;
                };
                let cur_recv = self.env[target_id];
                let new_recv = self.fresh_val();
                self.emit_raw(IrInst::IndexWrite {
                    new_recv,
                    receiver: cur_recv,
                    recv_ty,
                    index: idx_v,
                    idx_ty,
                    val: val_v,
                    val_ty,
                });
                self.env.insert(*target_id, new_recv);
            }
            HirStmt::While { cond, body, .. } => {
                let mut mutated = BTreeSet::new();
                collect_assigned_in_expr(cond, &mut mutated);
                collect_assigned_in_block(body, &mut mutated);
                let mutated_locals: Vec<LocalId> = mutated
                    .into_iter()
                    .filter(|id| self.env.contains_key(id))
                    .collect();

                let header_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();

                let init_args: Vec<ValueId> =
                    mutated_locals.iter().map(|id| self.env[id]).collect();
                self.terminate(IrTerminator::Jump {
                    target: header_bb,
                    args: init_args,
                });

                self.switch_to(header_bb);
                for &id in &mutated_locals {
                    let ty = self.local_tys[&id].clone();
                    let pv = self.add_block_param(header_bb, ty);
                    self.env.insert(id, pv);
                }

                // Allocate exit block params before lowering `body` so nested `break` edges match.
                let mut exit_param_vals = Vec::with_capacity(mutated_locals.len());
                for &id in &mutated_locals {
                    let ty = self.local_tys[&id].clone();
                    exit_param_vals.push(self.add_block_param(exit_bb, ty));
                }

                let cond_val = self.lower_expr(cond);
                if !self.terminated {
                    let cond_v = cond_val.unwrap();
                    let exit_args: Vec<ValueId> =
                        mutated_locals.iter().map(|id| self.env[id]).collect();
                    self.terminate(IrTerminator::BrIf {
                        cond: cond_v,
                        then_bb: body_bb,
                        then_args: Vec::new(),
                        else_bb: exit_bb,
                        else_args: exit_args,
                    });
                }

                self.loops.push(LoopTarget {
                    continue_bb: header_bb,
                    break_bb: exit_bb,
                    mutated_locals: mutated_locals.clone(),
                    result_ty: IrType::Unit,
                    exit_reached: true,
                });

                self.switch_to(body_bb);
                let _ = self.lower_block(body);
                if !self.terminated {
                    let back_args: Vec<ValueId> =
                        mutated_locals.iter().map(|id| self.env[id]).collect();
                    self.terminate(IrTerminator::Jump {
                        target: header_bb,
                        args: back_args,
                    });
                }

                self.loops.pop();
                self.switch_to(exit_bb);
                for (id, pv) in mutated_locals.into_iter().zip(exit_param_vals) {
                    self.env.insert(id, pv);
                }
            }
            HirStmt::WhileLet {
                pattern,
                scrutinee,
                body,
                ..
            } => {
                let mut mutated = BTreeSet::new();
                collect_assigned_in_expr(scrutinee, &mut mutated);
                collect_assigned_in_block(body, &mut mutated);
                let mutated_locals: Vec<LocalId> = mutated
                    .into_iter()
                    .filter(|id| self.env.contains_key(id))
                    .collect();

                let header_bb = self.new_block();
                let fail_bb = self.new_block();
                let exit_bb = self.new_block();

                let init_args: Vec<ValueId> =
                    mutated_locals.iter().map(|id| self.env[id]).collect();
                self.terminate(IrTerminator::Jump {
                    target: header_bb,
                    args: init_args,
                });

                self.switch_to(header_bb);
                for &id in &mutated_locals {
                    let ty = self.local_tys[&id].clone();
                    let pv = self.add_block_param(header_bb, ty);
                    self.env.insert(id, pv);
                }

                let mut exit_param_vals = Vec::with_capacity(mutated_locals.len());
                for &id in &mutated_locals {
                    let ty = self.local_tys[&id].clone();
                    exit_param_vals.push(self.add_block_param(exit_bb, ty));
                }

                let scrut_ty = lower_type(&scrutinee.ty);
                let scrut_val = self.lower_expr(scrutinee);
                // Snapshot SSA bindings after evaluating the scrutinee (before pattern bindings
                // overwrite anything) so `fail_bb` forwards the exact post-scrutinee state.
                let env_after_scrut = self.env.clone();

                if !self.terminated {
                    let sv = scrut_val.unwrap();
                    self.lower_pattern(pattern, sv, &scrut_ty, fail_bb);
                }

                self.loops.push(LoopTarget {
                    continue_bb: header_bb,
                    break_bb: exit_bb,
                    mutated_locals: mutated_locals.clone(),
                    result_ty: IrType::Unit,
                    exit_reached: true,
                });

                if !self.terminated {
                    let _ = self.lower_block(body);
                    if !self.terminated {
                        let back_args: Vec<ValueId> =
                            mutated_locals.iter().map(|id| self.env[id]).collect();
                        self.terminate(IrTerminator::Jump {
                            target: header_bb,
                            args: back_args,
                        });
                    }
                }
                self.loops.pop();

                self.switch_to(fail_bb);
                let exit_args: Vec<ValueId> = mutated_locals
                    .iter()
                    .map(|id| env_after_scrut[id])
                    .collect();
                self.terminate(IrTerminator::Jump {
                    target: exit_bb,
                    args: exit_args,
                });

                self.switch_to(exit_bb);
                for (id, pv) in mutated_locals.into_iter().zip(exit_param_vals) {
                    self.env.insert(id, pv);
                }
            }
            HirStmt::ForRange {
                var_id,
                var_ty,
                start,
                end,
                inclusive,
                body,
                ..
            } => {
                let Some(start_v) = self.lower_expr(start) else {
                    return;
                };
                let Some(end_v) = self.lower_expr(end) else {
                    return;
                };
                let ir_var_ty = lower_type(var_ty);
                self.lower_for_range_vals(*var_id, ir_var_ty, start_v, end_v, *inclusive, body);
            }
            HirStmt::ForCollection {
                var_id,
                var_ty,
                iter,
                body,
                ..
            } => {
                let iter_ty = lower_type(&iter.ty);
                let Some(iter_v) = self.lower_expr(iter) else {
                    return;
                };
                let ir_var_ty = lower_type(var_ty);
                match iter_ty {
                    IrType::Range(kind @ (RangeKind::HalfOpen | RangeKind::Inclusive), _) => {
                        let s_dst = self.fresh_val();
                        let start_v = self.emit(IrInst::RangeStart {
                            dst: s_dst,
                            kind,
                            elem_ty: ir_var_ty.clone(),
                            range: iter_v,
                        });
                        let e_dst = self.fresh_val();
                        let end_v = self.emit(IrInst::RangeEnd {
                            dst: e_dst,
                            kind,
                            elem_ty: ir_var_ty.clone(),
                            range: iter_v,
                        });
                        self.lower_for_range_vals(
                            *var_id,
                            ir_var_ty,
                            start_v,
                            end_v,
                            kind == RangeKind::Inclusive,
                            body,
                        );
                    }
                    IrType::DynArray(_) | IrType::Array(_, _) => {
                        self.lower_for_collection_snapshot(*var_id, ir_var_ty, iter_v, iter_ty, body);
                    }
                    _ => {}
                }
            }
            HirStmt::Expr(e) => {
                let _ = self.lower_expr(e);
            }
        }
    }

    /// Lowers `for i in start..end` / `for i in start..=end` with a dedicated `step_bb` so
    /// `continue` always advances `i` and inclusive `..=` never overflows at `T::MAX`.
    ///
    /// For inclusive ranges, entry is guarded by `start <= end` and the step block checks
    /// `i_cur == end_v` *before* incrementing so iterating up to `T::MAX` exits cleanly.
    fn lower_for_range_vals(
        &mut self,
        var_id: LocalId,
        var_ty: IrType,
        start_v: ValueId,
        end_v: ValueId,
        inclusive: bool,
        body: &HirBlock,
    ) {
        let mut mutated = BTreeSet::new();
        collect_assigned_in_block(body, &mut mutated);
        let mutated_locals: Vec<LocalId> = mutated
            .into_iter()
            .filter(|id| self.env.contains_key(id))
            .collect();

        let header_bb = self.new_block();
        let step_bb = self.new_block();
        let exit_bb = self.new_block();

        let mut exit_param_vals = Vec::with_capacity(mutated_locals.len());
        for &id in &mutated_locals {
            let ty = self.local_tys[&id].clone();
            exit_param_vals.push(self.add_block_param(exit_bb, ty));
        }

        let init_mut_args: Vec<ValueId> = mutated_locals.iter().map(|id| self.env[id]).collect();
        let mut init_hdr_args = Vec::with_capacity(1 + init_mut_args.len());
        init_hdr_args.push(start_v);
        init_hdr_args.extend_from_slice(&init_mut_args);

        if inclusive {
            // Skip the loop immediately when `start > end` so `header_bb` always executes at least once.
            let pre_dst = self.fresh_val();
            let pre_ok = self.emit(IrInst::Cmp {
                dst: pre_dst,
                op: IrCmpOp::Le,
                ty: var_ty.clone(),
                lhs: start_v,
                rhs: end_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond: pre_ok,
                then_bb: header_bb,
                then_args: init_hdr_args,
                else_bb: exit_bb,
                else_args: init_mut_args,
            });
        } else {
            self.terminate(IrTerminator::Jump {
                target: header_bb,
                args: init_hdr_args,
            });
        }

        // Header block params: `(i_cur, mutated_locals...)`
        self.switch_to(header_bb);
        let i_cur = self.add_block_param(header_bb, var_ty.clone());
        for &id in &mutated_locals {
            let ty = self.local_tys[&id].clone();
            let pv = self.add_block_param(header_bb, ty);
            self.env.insert(id, pv);
        }

        let body_bb = if !inclusive {
            let b = self.new_block();
            let c_dst = self.fresh_val();
            let cond = self.emit(IrInst::Cmp {
                dst: c_dst,
                op: IrCmpOp::Lt,
                ty: var_ty.clone(),
                lhs: i_cur,
                rhs: end_v,
            });
            let exit_args: Vec<ValueId> = mutated_locals.iter().map(|id| self.env[id]).collect();
            self.terminate(IrTerminator::BrIf {
                cond,
                then_bb: b,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: exit_args,
            });
            b
        } else {
            header_bb
        };

        // Step block receives updated `mutated_locals` from body fallthrough or `continue`.
        let mut step_mut_params = Vec::with_capacity(mutated_locals.len());
        for &id in &mutated_locals {
            let ty = self.local_tys[&id].clone();
            step_mut_params.push(self.add_block_param(step_bb, ty));
        }

        self.loops.push(LoopTarget {
            continue_bb: step_bb,
            break_bb: exit_bb,
            mutated_locals: mutated_locals.clone(),
            result_ty: IrType::Unit,
            exit_reached: true,
        });

        if body_bb != header_bb {
            self.switch_to(body_bb);
        }
        self.local_tys.insert(var_id, var_ty.clone());
        self.env.insert(var_id, i_cur);
        let _ = self.lower_block(body);
        if !self.terminated {
            let step_args: Vec<ValueId> = mutated_locals.iter().map(|id| self.env[id]).collect();
            self.terminate(IrTerminator::Jump {
                target: step_bb,
                args: step_args,
            });
        }
        self.loops.pop();

        // Emit `step_bb`: advance counter and jump back to `header_bb` (or exit if inclusive end reached).
        self.switch_to(step_bb);
        let emit_one = |b: &mut FnBuilder, ty: &IrType| -> ValueId {
            let dst = b.fresh_val();
            match ty {
                IrType::Int(k) if k.is_signed() => b.emit(IrInst::ConstInt {
                    dst,
                    ty: ty.clone(),
                    val: 1,
                }),
                IrType::Int(_) => b.emit(IrInst::ConstUint {
                    dst,
                    ty: ty.clone(),
                    val: 1,
                }),
                _ => unreachable!(),
            }
        };

        if inclusive {
            // Check equality before incrementing so `end_v == T::MAX` cannot wrap or trap.
            let done_dst = self.fresh_val();
            let done = self.emit(IrInst::Cmp {
                dst: done_dst,
                op: IrCmpOp::Eq,
                ty: var_ty.clone(),
                lhs: i_cur,
                rhs: end_v,
            });
            let inc_bb = self.new_block();
            self.terminate(IrTerminator::BrIf {
                cond: done,
                then_bb: exit_bb,
                then_args: step_mut_params.clone(),
                else_bb: inc_bb,
                else_args: Vec::new(),
            });
            self.switch_to(inc_bb);
            let one = emit_one(self, &var_ty);
            let next_dst = self.fresh_val();
            let i_next = self.emit(IrInst::Binary {
                dst: next_dst,
                op: IrBinOp::Add,
                ty: var_ty,
                lhs: i_cur,
                rhs: one,
                checked: false,
            });
            let mut back_args = Vec::with_capacity(1 + step_mut_params.len());
            back_args.push(i_next);
            back_args.extend_from_slice(&step_mut_params);
            self.terminate(IrTerminator::Jump {
                target: header_bb,
                args: back_args,
            });
        } else {
            let one = emit_one(self, &var_ty);
            let next_dst = self.fresh_val();
            let i_next = self.emit(IrInst::Binary {
                dst: next_dst,
                op: IrBinOp::Add,
                ty: var_ty,
                lhs: i_cur,
                rhs: one,
                checked: false,
            });
            let mut back_args = Vec::with_capacity(1 + step_mut_params.len());
            back_args.push(i_next);
            back_args.extend_from_slice(&step_mut_params);
            self.terminate(IrTerminator::Jump {
                target: header_bb,
                args: back_args,
            });
        }

        self.switch_to(exit_bb);
        for (id, pv) in mutated_locals.into_iter().zip(exit_param_vals) {
            self.env.insert(id, pv);
        }
    }

    /// Lowers `for item in array` via CoW snapshot iteration (`LANGUAGE.md §3.1`):
    /// holds an immutable SSA handle `snap_v` and precomputed length `len_v` across the loop so
    /// mutating the original array binding inside the body triggers copy-on-write while the
    /// loop continues reading the original snapshot.
    fn lower_for_collection_snapshot(
        &mut self,
        var_id: LocalId,
        elem_ty: IrType,
        snap_v: ValueId,
        coll_ty: IrType,
        body: &HirBlock,
    ) {
        let len_v = match &coll_ty {
            IrType::DynArray(_) => {
                let len_dst = self.fresh_val();
                self.emit(IrInst::ReadMethod {
                    dst: len_dst,
                    op: ReadMethodOp::DynArrayLen,
                    receiver: snap_v,
                    recv_ty: coll_ty.clone(),
                    args: Vec::new(),
                    arg_tys: Vec::new(),
                    ret_ty: IrType::Int(IntKind::Usize),
                })
            }
            IrType::Array(_, n) => {
                let len_dst = self.fresh_val();
                self.emit(IrInst::ConstUint {
                    dst: len_dst,
                    ty: IrType::Int(IntKind::Usize),
                    val: *n as u128,
                })
            }
            _ => unreachable!(),
        };
        let zero_dst = self.fresh_val();
        let zero_v = self.emit(IrInst::ConstUint {
            dst: zero_dst,
            ty: IrType::Int(IntKind::Usize),
            val: 0,
        });

        let mut mutated = BTreeSet::new();
        collect_assigned_in_block(body, &mut mutated);
        let mutated_locals: Vec<LocalId> = mutated
            .into_iter()
            .filter(|id| self.env.contains_key(id))
            .collect();

        let header_bb = self.new_block();
        let body_bb = self.new_block();
        let step_bb = self.new_block();
        let exit_bb = self.new_block();

        let mut exit_param_vals = Vec::with_capacity(mutated_locals.len());
        for &id in &mutated_locals {
            let ty = self.local_tys[&id].clone();
            exit_param_vals.push(self.add_block_param(exit_bb, ty));
        }

        let mut init_hdr_args = Vec::with_capacity(1 + mutated_locals.len());
        init_hdr_args.push(zero_v);
        for &id in &mutated_locals {
            init_hdr_args.push(self.env[&id]);
        }
        self.terminate(IrTerminator::Jump {
            target: header_bb,
            args: init_hdr_args,
        });

        self.switch_to(header_bb);
        let idx_cur = self.add_block_param(header_bb, IrType::Int(IntKind::Usize));
        for &id in &mutated_locals {
            let ty = self.local_tys[&id].clone();
            let pv = self.add_block_param(header_bb, ty);
            self.env.insert(id, pv);
        }

        let cmp_dst = self.fresh_val();
        let cond = self.emit(IrInst::Cmp {
            dst: cmp_dst,
            op: IrCmpOp::Lt,
            ty: IrType::Int(IntKind::Usize),
            lhs: idx_cur,
            rhs: len_v,
        });
        let exit_args: Vec<ValueId> = mutated_locals.iter().map(|id| self.env[id]).collect();
        self.terminate(IrTerminator::BrIf {
            cond,
            then_bb: body_bb,
            then_args: Vec::new(),
            else_bb: exit_bb,
            else_args: exit_args,
        });

        let mut step_mut_params = Vec::with_capacity(mutated_locals.len());
        for &id in &mutated_locals {
            let ty = self.local_tys[&id].clone();
            step_mut_params.push(self.add_block_param(step_bb, ty));
        }

        self.loops.push(LoopTarget {
            continue_bb: step_bb,
            break_bb: exit_bb,
            mutated_locals: mutated_locals.clone(),
            result_ty: IrType::Unit,
            exit_reached: true,
        });

        self.switch_to(body_bb);
        let item_dst = self.fresh_val();
        let item_v = self.emit(IrInst::IndexRead {
            dst: item_dst,
            receiver: snap_v,
            recv_ty: coll_ty,
            index: idx_cur,
            idx_ty: IrType::Int(IntKind::Usize),
            elem_ty: elem_ty.clone(),
        });
        self.local_tys.insert(var_id, elem_ty);
        self.env.insert(var_id, item_v);
        let _ = self.lower_block(body);
        if !self.terminated {
            let step_args: Vec<ValueId> = mutated_locals.iter().map(|id| self.env[id]).collect();
            self.terminate(IrTerminator::Jump {
                target: step_bb,
                args: step_args,
            });
        }
        self.loops.pop();

        self.switch_to(step_bb);
        let one_dst = self.fresh_val();
        let one_v = self.emit(IrInst::ConstUint {
            dst: one_dst,
            ty: IrType::Int(IntKind::Usize),
            val: 1,
        });
        let next_dst = self.fresh_val();
        let idx_next = self.emit(IrInst::Binary {
            dst: next_dst,
            op: IrBinOp::Add,
            ty: IrType::Int(IntKind::Usize),
            lhs: idx_cur,
            rhs: one_v,
            checked: false,
        });
        let mut back_args = Vec::with_capacity(1 + step_mut_params.len());
        back_args.push(idx_next);
        back_args.extend_from_slice(&step_mut_params);
        self.terminate(IrTerminator::Jump {
            target: header_bb,
            args: back_args,
        });

        self.switch_to(exit_bb);
        for (id, pv) in mutated_locals.into_iter().zip(exit_param_vals) {
            self.env.insert(id, pv);
        }
    }

    /// Lowers a Stage 3 [`HirExpr`] into SSA instructions and returns its resulting [`ValueId`].
    ///
    /// Evaluates operands and call arguments strictly left-to-right. Returns `None` when
    /// lowering the expression terminates the current control-flow path (e.g., `return`,
    /// `break`, `continue`, `panic`, `exit`, or a diverging `Never`-typed call/loop).
    fn lower_expr(&mut self, expr: &HirExpr) -> Option<ValueId> {
        let ty = lower_type(&expr.ty);
        match &expr.kind {
            HirExprKind::IntLit(v) => {
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstInt { dst, ty, val: *v }))
            }
            HirExprKind::UintLit(v) => {
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstUint { dst, ty, val: *v }))
            }
            HirExprKind::FloatLit(v) => {
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstFloat { dst, ty, val: *v }))
            }
            HirExprKind::BoolLit(b) => {
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstBool { dst, val: *b }))
            }
            HirExprKind::CharLit(c) => {
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstChar { dst, val: *c }))
            }
            HirExprKind::StrLit(s) => {
                let str_id = self.intern_string(s);
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstStr { dst, str_id }))
            }
            HirExprKind::BytesLit(b) => {
                let bytes_id = self.intern_bytes(b);
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstBytes { dst, bytes_id }))
            }
            HirExprKind::NullLit => {
                let inner_ty = match ty {
                    IrType::Nullable(inner) => *inner,
                    other => other,
                };
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstNull { dst, inner_ty }))
            }
            HirExprKind::UnitLit => Some(self.emit_unit()),
            HirExprKind::Local(id, _) => Some(self.env[id]),
            HirExprKind::MakeSome(inner) => {
                let inner_ty = lower_type(&inner.ty);
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::MakeSome { dst, inner_ty, val }))
            }
            HirExprKind::UnwrapNullable(inner) => {
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::NullableUnwrap {
                    dst,
                    inner_ty: ty,
                    val,
                }))
            }
            HirExprKind::OptChain {
                scrutinee,
                binding: (bind_id, _, bind_ty),
                some_expr,
            } => {
                let scrut_ty = lower_type(&scrutinee.ty);
                let inner_ty = match scrut_ty {
                    IrType::Nullable(i) => *i,
                    other => other,
                };
                let res_inner = match &ty {
                    IrType::Nullable(i) => (**i).clone(),
                    other => other.clone(),
                };
                let scrut_v = self.lower_expr(scrutinee)?;
                let is_some_dst = self.fresh_val();
                let is_some = self.emit(IrInst::NullableIsSome {
                    dst: is_some_dst,
                    inner_ty: inner_ty.clone(),
                    val: scrut_v,
                });

                let env_before = self.env.clone();
                let some_bb = self.new_block();
                let null_bb = self.new_block();
                self.terminate(IrTerminator::BrIf {
                    cond: is_some,
                    then_bb: some_bb,
                    then_args: Vec::new(),
                    else_bb: null_bb,
                    else_args: Vec::new(),
                });

                self.switch_to(some_bb);
                self.env = env_before.clone();
                let unwrapped_dst = self.fresh_val();
                let unwrapped = self.emit(IrInst::NullableUnwrap {
                    dst: unwrapped_dst,
                    inner_ty,
                    val: scrut_v,
                });
                let ir_bind_ty = lower_type(bind_ty);
                self.local_tys.insert(*bind_id, ir_bind_ty);
                self.env.insert(*bind_id, unwrapped);

                let some_expr_ty = lower_type(&some_expr.ty);
                let some_raw = self.lower_expr(some_expr);
                let some_exit = if !self.terminated {
                    let sv = some_raw.unwrap();
                    // Flatten nested optionals: wrap only when `some_expr` is non-nullable.
                    let wrapped = if matches!(some_expr_ty, IrType::Nullable(_)) {
                        sv
                    } else {
                        let ms = self.fresh_val();
                        self.emit(IrInst::MakeSome {
                            dst: ms,
                            inner_ty: res_inner.clone(),
                            val: sv,
                        })
                    };
                    Some((self.cur_bb, Some(wrapped), self.env.clone()))
                } else {
                    None
                };

                self.switch_to(null_bb);
                self.env = env_before.clone();
                let null_dst = self.fresh_val();
                let null_v = self.emit(IrInst::ConstNull {
                    dst: null_dst,
                    inner_ty: res_inner,
                });
                let null_exit = Some((self.cur_bb, Some(null_v), self.env.clone()));

                self.merge_two_branches(env_before, some_exit, null_exit, &ty)
            }
            HirExprKind::Coalesce { lhs, rhs } => {
                let lhs_ty = lower_type(&lhs.ty);
                let inner_ty = match lhs_ty {
                    IrType::Nullable(i) => *i,
                    other => other,
                };
                let lval = self.lower_expr(lhs)?;
                let is_some_dst = self.fresh_val();
                let is_some = self.emit(IrInst::NullableIsSome {
                    dst: is_some_dst,
                    inner_ty: inner_ty.clone(),
                    val: lval,
                });

                let env_before = self.env.clone();
                let some_bb = self.new_block();
                let null_bb = self.new_block();
                self.terminate(IrTerminator::BrIf {
                    cond: is_some,
                    then_bb: some_bb,
                    then_args: Vec::new(),
                    else_bb: null_bb,
                    else_args: Vec::new(),
                });

                self.switch_to(some_bb);
                self.env = env_before.clone();
                let unwrapped_dst = self.fresh_val();
                let unwrapped = self.emit(IrInst::NullableUnwrap {
                    dst: unwrapped_dst,
                    inner_ty: inner_ty.clone(),
                    val: lval,
                });
                let some_res = if matches!(ty, IrType::Nullable(_)) {
                    let ms = self.fresh_val();
                    self.emit(IrInst::MakeSome {
                        dst: ms,
                        inner_ty,
                        val: unwrapped,
                    })
                } else {
                    unwrapped
                };
                let some_exit = Some((self.cur_bb, Some(some_res), self.env.clone()));

                self.switch_to(null_bb);
                self.env = env_before.clone();
                let rhs_val = self.lower_expr(rhs);
                let null_exit = (!self.terminated).then_some((self.cur_bb, rhs_val, self.env.clone()));

                self.merge_two_branches(env_before, some_exit, null_exit, &ty)
            }
            HirExprKind::MakeRange { kind, start, end } => {
                let elem_ty = match &ty {
                    IrType::Range(_, e) => e.as_deref().cloned(),
                    _ => None,
                };
                let sv = match start {
                    Some(s) => Some(self.lower_expr(s)?),
                    None => None,
                };
                let ev = match end {
                    Some(e) => Some(self.lower_expr(e)?),
                    None => None,
                };
                let dst = self.fresh_val();
                Some(self.emit(IrInst::MakeRange {
                    dst,
                    kind: *kind,
                    elem_ty,
                    start: sv,
                    end: ev,
                }))
            }
            HirExprKind::MakeVariant { tag, payloads } => {
                let mut p_vals = Vec::with_capacity(payloads.len());
                for p in payloads {
                    let pty = lower_type(&p.ty);
                    let pv = self.lower_expr(p)?;
                    p_vals.push((pv, pty));
                }
                let tag_idx = ty.variant_or_adt_tag_index(tag, self.type_defs).unwrap_or(0);
                Some(self.emit_variant_ctor(ty, tag_idx, p_vals))
            }
            HirExprKind::WidenVariant { expr: inner } => {
                let src_ty = lower_type(&inner.ty);
                let src_v = self.lower_expr(inner)?;
                self.lower_widen_variant(src_v, &src_ty, &ty)
            }
            HirExprKind::MakeRecord { fields } => {
                let mut fvals = Vec::with_capacity(fields.len());
                for (_, fexpr) in fields {
                    let fty = lower_type(&fexpr.ty);
                    let fv = self.lower_expr(fexpr)?;
                    fvals.push((fv, fty));
                }
                Some(self.emit_record_ctor(ty, fvals))
            }
            HirExprKind::RecordUpdate { base, updates } => {
                // Evaluate `base` first, then updated field values left-to-right, then read
                // unmodified fields from `base` right before constructing the record so
                // `Drop(base)` lands immediately before `AllocBoxedRecord` for FBIP reuse.
                let base_v = self.lower_expr(base)?;
                let mut upd_map: HashMap<usize, ValueId> = HashMap::new();
                for (idx, _, uexpr) in updates {
                    let uv = self.lower_expr(uexpr)?;
                    upd_map.insert(*idx, uv);
                }
                let field_tys = self.record_field_tys(&ty);
                let mut fvals = Vec::with_capacity(field_tys.len());
                for (i, fty) in field_tys.into_iter().enumerate() {
                    let fv = if let Some(&uv) = upd_map.get(&i) {
                        uv
                    } else if fty.has_runtime_repr() {
                        let dst = self.fresh_val();
                        self.emit(IrInst::RecordField {
                            dst,
                            val: base_v,
                            container_ty: ty.clone(),
                            field_idx: i,
                            field_ty: fty.clone(),
                        })
                    } else {
                        self.emit_unit()
                    };
                    fvals.push((fv, fty));
                }
                Some(self.emit_record_ctor(ty, fvals))
            }
            HirExprKind::MakeTuple(elems) => {
                let mut evals = Vec::with_capacity(elems.len());
                for e in elems {
                    let ety = lower_type(&e.ty);
                    let ev = self.lower_expr(e)?;
                    evals.push((ev, ety));
                }
                let dst = self.fresh_val();
                Some(self.emit(IrInst::MakeTuple {
                    dst,
                    ty,
                    elems: evals,
                }))
            }
            HirExprKind::TupleIndex { receiver, index } => {
                let recv_ty = lower_type(&receiver.ty);
                let rv = self.lower_expr(receiver)?;
                if !matches!(ty, IrType::Unit | IrType::Never) {
                    let dst = self.fresh_val();
                    Some(self.emit(IrInst::TupleField {
                        dst,
                        val: rv,
                        container_ty: recv_ty,
                        index: *index,
                        elem_ty: ty,
                    }))
                } else {
                    Some(self.emit_unit())
                }
            }
            HirExprKind::MakeArray(elems) => {
                let elem_ty = match &ty {
                    IrType::Array(e, _) => (**e).clone(),
                    _ => IrType::Unit,
                };
                let mut evals = Vec::with_capacity(elems.len());
                for e in elems {
                    evals.push(self.lower_expr(e)?);
                }
                let dst = self.fresh_val();
                Some(self.emit(IrInst::MakeArray {
                    dst,
                    ty,
                    elem_ty,
                    elems: evals,
                }))
            }
            HirExprKind::MakeArrayRepeat { elem, count } => {
                let elem_ty = lower_type(&elem.ty);
                let ev = self.lower_expr(elem)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::MakeArrayRepeat {
                    dst,
                    ty,
                    elem_ty,
                    elem: ev,
                    count: *count,
                }))
            }
            HirExprKind::ConstRef(const_id) => {
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ConstData {
                    dst,
                    const_id: *const_id,
                    ty,
                }))
            }
            HirExprKind::MakeClosure {
                fn_id,
                captures,
                vtable,
            } => {
                let mut cap_vals = Vec::with_capacity(captures.len());
                for c in captures {
                    let cty = lower_type(&c.ty);
                    let cv = self.lower_expr(c)?;
                    cap_vals.push((cv, cty));
                }
                let dst = self.fresh_val();
                Some(
                    self.emit(IrInst::MakeClosure {
                        vtable: vtable
                            .as_ref()
                            .map(|(id, fs)| (*id, fs.iter().map(|f| f.0 as usize).collect())),
                        dst,
                        ty,
                        fn_idx: fn_id.0 as usize,
                        captures: cap_vals,
                    }),
                )
            }
            HirExprKind::FnValue {
                fn_id,
                display_name,
            } => {
                let name_str_id = self.intern_string(display_name);
                let dst = self.fresh_val();
                Some(self.emit(IrInst::FnValue {
                    dst,
                    ty,
                    fn_idx: fn_id.0 as usize,
                    name_str_id,
                }))
            }
            HirExprKind::LoadCapture { index } => {
                let env = self
                    .closure_env_val
                    .expect("LoadCapture lowered outside closure function");
                let offset = self.capture_offsets[*index];
                if ty.has_runtime_repr() {
                    let dst = self.fresh_val();
                    Some(self.emit(IrInst::LoadCapture {
                        dst,
                        env,
                        index: *index,
                        offset,
                        ty,
                    }))
                } else {
                    Some(self.emit_unit())
                }
            }
            HirExprKind::CallIndirect {
                callee,
                args,
                slot,
                mut_local,
            } => {
                let callee_ty = lower_type(&callee.ty);
                // Dyn-trait `&mut self` dispatch returns `(ret_val, updated_receiver)` as a tuple
                // so the caller can restore the updated trait object into its owning place path.
                if let (Some(id), Some(index)) = (mut_local, slot) {
                    let path = self.projections(callee)?;
                    let mut values = vec![];
                    for arg in args {
                        values.push(self.lower_expr(arg)?);
                    }
                    let (object, parents) = self.split_place(self.env[id], path);
                    let pair_ty = IrType::Tuple(vec![ty.clone(), callee_ty.clone()]);
                    let dst = self.fresh_val();
                    let pair = self.emit(IrInst::CallIndirect {
                        dst,
                        slot: Some(*index),
                        mut_out: None,
                        callee: object,
                        callee_ty: callee_ty.clone(),
                        args: values,
                        arg_tys: args.iter().map(|a| lower_type(&a.ty)).collect(),
                        ret_ty: pair_ty.clone(),
                    });
                    let dst = self.fresh_val();
                    let updated = self.emit(IrInst::TupleField {
                        dst,
                        val: pair,
                        container_ty: pair_ty.clone(),
                        index: 1,
                        elem_ty: callee_ty,
                    });
                    let root = self.restore_place(updated, parents);
                    self.env.insert(*id, root);
                    let dst = self.fresh_val();
                    return Some(if ty.has_runtime_repr() {
                        self.emit(IrInst::TupleField {
                            dst,
                            val: pair,
                            container_ty: pair_ty,
                            index: 0,
                            elem_ty: ty,
                        })
                    } else {
                        self.emit_unit()
                    });
                }
                let cv = self.lower_expr(callee)?;
                let mut arg_vals = Vec::with_capacity(args.len());
                let mut arg_tys = Vec::with_capacity(args.len());
                let mut steps = vec![];
                for (i, a) in args.iter().enumerate() {
                    arg_tys.push(lower_type(&a.ty));
                    if i == 0
                        && let Some(lid) = mut_local
                    {
                        steps = self.projections(a)?;
                        arg_vals.push(self.env[lid]);
                    } else {
                        arg_vals.push(self.lower_expr(a)?);
                    }
                }
                let mut parents = vec![];
                let mut_out = mut_local.map(|id| {
                    (arg_vals[0], parents) = self.split_place(self.env[&id], steps);
                    (self.fresh_val(), arg_tys[0].clone())
                });
                let dst = self.fresh_val();
                self.emit_raw(IrInst::CallIndirect {
                    slot: *slot,
                    mut_out: mut_out.clone(),
                    dst,
                    callee: cv,
                    callee_ty,
                    args: arg_vals,
                    arg_tys,
                    ret_ty: ty,
                });
                if let (Some(id), Some((v, _))) = (mut_local, mut_out) {
                    let root = self.restore_place(v, parents);
                    self.env.insert(*id, root);
                }
                Some(dst)
            }
            HirExprKind::CollectionMap { receiver, func } => {
                self.lower_collection_map(receiver, func, &ty)
            }
            HirExprKind::CollectionFilter { receiver, func } => {
                self.lower_collection_filter(receiver, func, &ty)
            }
            HirExprKind::CollectionFold {
                receiver,
                init,
                func,
            } => self.lower_collection_fold(receiver, init, func, &ty),
            HirExprKind::WrapNominal(inner) => {
                // Direct ADT construction fast-path (`List(#Cons(h, t))` -> `AllocBoxedVariant`)
                // avoids building an intermediate unboxed variant and enables FBIP node reuse.
                if let IrType::Nominal(nref) = &ty
                    && matches!(self.type_defs[nref.id.0 as usize].kind, IrTypeDefKind::Adt { .. })
                    && let HirExprKind::MakeVariant { tag, payloads } = &inner.kind
                {
                    let mut p_vals = Vec::with_capacity(payloads.len());
                    for p in payloads {
                        let pty = lower_type(&p.ty);
                        let pv = self.lower_expr(p)?;
                        p_vals.push((pv, pty));
                    }
                    let tag_idx = ty.variant_or_adt_tag_index(tag, self.type_defs).unwrap_or(0);
                    return Some(self.emit_variant_ctor(ty, tag_idx, p_vals));
                }
                let from_ty = lower_type(&inner.ty);
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::WrapNominal {
                    dst,
                    from_ty,
                    to_ty: ty,
                    val,
                }))
            }
            HirExprKind::UnwrapNominal(inner) => {
                let from_ty = lower_type(&inner.ty);
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::UnwrapNominal {
                    dst,
                    from_ty,
                    to_ty: ty,
                    val,
                }))
            }
            HirExprKind::StrConcat { lhs, rhs } => {
                let lval = self.lower_expr(lhs)?;
                let rval = self.lower_expr(rhs)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::StrConcat {
                    dst,
                    lhs: lval,
                    rhs: rval,
                }))
            }
            HirExprKind::ToStr(inner) => {
                let inner_ty = lower_type(&inner.ty);
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::ToStr {
                    dst,
                    val,
                    ty: inner_ty,
                }))
            }
            HirExprKind::Hash(inner) => {
                let inner_ty = lower_type(&inner.ty);
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::Hash {
                    dst,
                    val,
                    ty: inner_ty,
                }))
            }
            HirExprKind::Index { receiver, index } => {
                let recv_ty = lower_type(&receiver.ty);
                let idx_ty = lower_type(&index.ty);
                let rv = self.lower_expr(receiver)?;
                let iv = self.lower_expr(index)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::IndexRead {
                    dst,
                    receiver: rv,
                    recv_ty,
                    index: iv,
                    idx_ty,
                    elem_ty: ty,
                }))
            }
            HirExprKind::FieldAccess {
                receiver,
                field,
                field_index,
            } => {
                let recv_ty = lower_type(&receiver.ty);
                let rv = self.lower_expr(receiver)?;
                if recv_ty == IrType::RcStats {
                    let field_idx = match field.as_str() {
                        "allocs" => 0,
                        "frees" => 1,
                        "live_bytes" => 2,
                        "fbip_reuses" => 3,
                        "sidecars_alloc" => 4,
                        "sidecars_freed" => 5,
                        _ => 0,
                    };
                    let dst = self.fresh_val();
                    Some(self.emit(IrInst::StructField {
                        dst,
                        val: rv,
                        ty: recv_ty,
                        field_idx,
                        field_ty: ty,
                    }))
                } else if !matches!(ty, IrType::Unit | IrType::Never) {
                    let dst = self.fresh_val();
                    Some(self.emit(IrInst::RecordField {
                        dst,
                        val: rv,
                        container_ty: recv_ty,
                        field_idx: *field_index,
                        field_ty: ty,
                    }))
                } else {
                    Some(self.emit_unit())
                }
            }
            HirExprKind::Try {
                scrutinee,
                ok_ty,
                target_ret_ty,
            } => {
                let src_ty = lower_type(&scrutinee.ty);
                let ok_ir_ty = lower_type(ok_ty);
                let ret_ir_ty = lower_type(target_ret_ty);
                let scrut_v = self.lower_expr(scrutinee)?;
                self.lower_try_expr(scrut_v, &src_ty, &ok_ir_ty, &ret_ir_ty)
            }
            HirExprKind::CtorCall { op, args } => {
                let mut arg_vals = Vec::with_capacity(args.len());
                let mut arg_tys = Vec::with_capacity(args.len());
                for a in args {
                    arg_tys.push(lower_type(&a.ty));
                    arg_vals.push(self.lower_expr(a)?);
                }
                // `RawVal.alloc(val)` lowers to first-class `AllocBox` so FBIP can pair `drop` + `alloc_box`!
                // Construct a one-shot reply on the sender and invoke its builder
                // through the normal closure ABI before transferring the message.
                if matches!(op, CtorOp::Concurrent(ConcOp::Ask | ConcOp::AskTimeout)) {
                    let callee = arg_vals.pop().unwrap();
                    let callee_ty = arg_tys.pop().unwrap();
                    let IrType::Fn { params, ret } = &callee_ty else {
                        unreachable!()
                    };
                    let msg = (**ret).clone();
                    let reply = self.fresh_val();
                    let waiter = self.fresh_val();
                    self.emit_raw(IrInst::ReplyNew {
                        dst: reply,
                        waiter,
                        worker: arg_vals[0],
                        ty: params[0].clone(),
                    });
                    let dst = self.fresh_val();
                    self.emit(IrInst::CallIndirect {
                        dst,
                        mut_out: None,
                        slot: None,
                        callee,
                        callee_ty: callee_ty.clone(),
                        args: vec![reply],
                        arg_tys: params.clone(),
                        ret_ty: msg.clone(),
                    });
                    arg_vals.extend([waiter, dst]);
                    arg_tys.extend([IrType::Int(IntKind::Usize), msg]);
                }
                if *op == CtorOp::WeakNew {
                    let dst = self.fresh_val();
                    return Some(self.emit(IrInst::WeakNew {
                        dst,
                        val: arg_vals[0],
                        target: arg_tys[0].clone(),
                    }));
                }
                if *op == CtorOp::RawValAlloc {
                    let elem_ty = match &ty {
                        IrType::RawVal(e) => (**e).clone(),
                        _ => arg_tys[0].clone(),
                    };
                    let dst = self.fresh_val();
                    return Some(self.emit(IrInst::AllocBox {
                        dst,
                        elem_ty,
                        val: arg_vals[0],
                    }));
                }
                let dst = self.fresh_val();
                Some(self.emit(IrInst::CtorCall {
                    dst,
                    op: *op,
                    args: arg_vals,
                    arg_tys,
                    ret_ty: ty,
                }))
            }
            HirExprKind::MethodCall { receiver, op, args } => {
                let recv_ty = lower_type(&receiver.ty);
                let rv = self.lower_expr(receiver)?;
                let mut arg_vals = Vec::with_capacity(args.len());
                let mut arg_tys = Vec::with_capacity(args.len());
                for a in args {
                    arg_tys.push(lower_type(&a.ty));
                    arg_vals.push(self.lower_expr(a)?);
                }
                let dst = self.fresh_val();
                if *op == ReadMethodOp::WeakIsAlive {
                    return Some(self.emit(IrInst::WeakIsAlive { dst, val: rv }));
                }
                if *op == ReadMethodOp::WeakUpgrade {
                    let IrType::Weak(target) = recv_ty else {
                        unreachable!()
                    };
                    return Some(self.emit(IrInst::WeakUpgrade {
                        dst,
                        val: rv,
                        target: *target,
                    }));
                }
                Some(self.emit(IrInst::ReadMethod {
                    dst,
                    op: *op,
                    receiver: rv,
                    recv_ty,
                    args: arg_vals,
                    arg_tys,
                    ret_ty: ty,
                }))
            }
            HirExprKind::MutMethodCall {
                place,
                target_id,
                target_ty,
                op,
                args,
                ..
            } => {
                let steps = if let Some(p) = place {
                    self.projections(p)?
                } else {
                    vec![]
                };
                let recv_ty = lower_type(target_ty);
                let mut arg_vals = Vec::with_capacity(args.len());
                let mut arg_tys = Vec::with_capacity(args.len());
                for a in args {
                    arg_tys.push(lower_type(&a.ty));
                    arg_vals.push(self.lower_expr(a)?);
                }
                let (cur_recv, parents) = self.split_place(self.env[target_id], steps);
                let dst = self.fresh_val();
                let new_recv = self.fresh_val();
                self.emit_raw(IrInst::MutMethod {
                    dst,
                    new_recv,
                    op: *op,
                    receiver: cur_recv,
                    recv_ty,
                    args: arg_vals,
                    arg_tys,
                    ret_ty: ty,
                });
                let root = self.restore_place(new_recv, parents);
                self.env.insert(*target_id, root);
                Some(dst)
            }
            HirExprKind::TestingAssert { cond, msg } => {
                let cv = self.lower_expr(cond)?;
                let mv = match msg {
                    Some(m) => Some(self.lower_expr(m)?),
                    None => None,
                };
                let dst = self.fresh_val();
                Some(self.emit(IrInst::TestingAssert {
                    dst,
                    cond: cv,
                    msg: mv,
                }))
            }
            HirExprKind::TestingAssertEq {
                actual,
                expected,
                negate,
            } => {
                let op_ty = lower_type(&actual.ty);
                let av = self.lower_expr(actual)?;
                let ev = self.lower_expr(expected)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::TestingAssertEq {
                    dst,
                    actual: av,
                    expected: ev,
                    op_ty,
                    negate: *negate,
                }))
            }
            HirExprKind::TestingFail { msg } => {
                let mv = self.lower_expr(msg)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::TestingFail { dst, msg: mv }))
            }
            HirExprKind::TestingRcStats { body } => {
                // Bracket the body with raw RC counter snapshots and compute the delta.
                let b_dst = self.fresh_val();
                let before = self.emit(IrInst::RcRawSnapshot { dst: b_dst });
                let _ = self.lower_block(body);
                if self.terminated {
                    return None;
                }
                let a_dst = self.fresh_val();
                let after = self.emit(IrInst::RcRawSnapshot { dst: a_dst });
                let diff_dst = self.fresh_val();
                Some(self.emit(IrInst::RcStatsDiff {
                    dst: diff_dst,
                    before,
                    after,
                }))
            }
            HirExprKind::TestingAssertNoLeaks { body } => {
                let b_dst = self.fresh_val();
                let before = self.emit(IrInst::RcRawSnapshot { dst: b_dst });
                let _ = self.lower_block(body);
                if self.terminated {
                    return None;
                }
                let a_dst = self.fresh_val();
                let after = self.emit(IrInst::RcRawSnapshot { dst: a_dst });
                let diff_dst = self.fresh_val();
                let stats = self.emit(IrInst::RcStatsDiff {
                    dst: diff_dst,
                    before,
                    after,
                });
                let chk_dst = self.fresh_val();
                Some(self.emit(IrInst::TestingCheckNoLeaks {
                    dst: chk_dst,
                    stats,
                }))
            }
            HirExprKind::TestingExpectExit {
                expected_code,
                thunk_id,
            } => {
                let cv = self.lower_expr(expected_code)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::TestingExpectExit {
                    dst,
                    expected_code: cv,
                    thunk_id: *thunk_id,
                }))
            }
            HirExprKind::Unary { op, expr: inner } => {
                let operand = self.lower_expr(inner)?;
                let ir_op = match op {
                    HirUnaryOp::Neg => IrUnaryOp::Neg,
                    HirUnaryOp::Not => IrUnaryOp::Not,
                };
                let dst = self.fresh_val();
                Some(self.emit(IrInst::Unary {
                    dst,
                    op: ir_op,
                    ty,
                    operand,
                    checked: self.opts.checked_overflow && matches!(ir_op, IrUnaryOp::Neg),
                }))
            }
            HirExprKind::Binary { op, lhs, rhs } => match op {
                HirBinaryOp::And => {
                    let lval = self.lower_expr(lhs)?;
                    self.lower_short_circuit(lval, rhs, true)
                }
                HirBinaryOp::Or => {
                    let lval = self.lower_expr(lhs)?;
                    self.lower_short_circuit(lval, rhs, false)
                }
                HirBinaryOp::Add
                | HirBinaryOp::Sub
                | HirBinaryOp::Mul
                | HirBinaryOp::Div
                | HirBinaryOp::Rem => {
                    let lval = self.lower_expr(lhs)?;
                    let rval = self.lower_expr(rhs)?;
                    let bin_op = match op {
                        HirBinaryOp::Add => IrBinOp::Add,
                        HirBinaryOp::Sub => IrBinOp::Sub,
                        HirBinaryOp::Mul => IrBinOp::Mul,
                        HirBinaryOp::Div => IrBinOp::Div,
                        HirBinaryOp::Rem => IrBinOp::Rem,
                        _ => unreachable!(),
                    };
                    let dst = self.fresh_val();
                    Some(self.emit(IrInst::Binary {
                        dst,
                        op: bin_op,
                        ty,
                        lhs: lval,
                        rhs: rval,
                        checked: self.opts.checked_overflow,
                    }))
                }
                HirBinaryOp::Eq
                | HirBinaryOp::Ne
                | HirBinaryOp::Lt
                | HirBinaryOp::Le
                | HirBinaryOp::Gt
                | HirBinaryOp::Ge => {
                    let op_ty = lower_type(&lhs.ty);
                    let lval = self.lower_expr(lhs)?;
                    let rval = self.lower_expr(rhs)?;
                    let cmp_op = match op {
                        HirBinaryOp::Eq => IrCmpOp::Eq,
                        HirBinaryOp::Ne => IrCmpOp::Ne,
                        HirBinaryOp::Lt => IrCmpOp::Lt,
                        HirBinaryOp::Le => IrCmpOp::Le,
                        HirBinaryOp::Gt => IrCmpOp::Gt,
                        HirBinaryOp::Ge => IrCmpOp::Ge,
                        _ => unreachable!(),
                    };
                    let dst = self.fresh_val();
                    Some(self.emit(IrInst::Cmp {
                        dst,
                        op: cmp_op,
                        ty: op_ty,
                        lhs: lval,
                        rhs: rval,
                    }))
                }
            },
            HirExprKind::Widen {
                from,
                to,
                expr: inner,
            } => {
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::Widen {
                    dst,
                    from_ty: lower_type(from),
                    to_ty: lower_type(to),
                    val,
                }))
            }
            HirExprKind::TruncCast {
                from,
                to,
                expr: inner,
            } => {
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::TruncCast {
                    dst,
                    from_ty: lower_type(from),
                    to_ty: lower_type(to),
                    val,
                }))
            }
            HirExprKind::TryCast {
                from,
                to,
                expr: inner,
            } => {
                let val = self.lower_expr(inner)?;
                let dst = self.fresh_val();
                Some(self.emit(IrInst::TryCast {
                    dst,
                    from_ty: lower_type(from),
                    to_ty: lower_type(to),
                    val,
                }))
            }
            HirExprKind::Call {
                callee,
                callee_name,
                args,
            } => {
                let mut arg_vals = Vec::with_capacity(args.len());
                let mut mut_targets = Vec::new();
                // Evaluate all argument expressions and index projections strictly left-to-right
                // before splitting any `mut` container slots so no early exit leaves a hole.
                for (i, a) in args.iter().enumerate() {
                    if let Some(lid) = a.mut_local {
                        let steps = self.projections(&a.expr)?;
                        mut_targets.push((lid, i, steps));
                        arg_vals.push(self.env[&lid]);
                    } else {
                        arg_vals.push(self.lower_expr(&a.expr)?);
                    }
                }
                let mut restores = vec![];
                for (lid, i, steps) in mut_targets {
                    let (v, parents) = self.split_place(self.env[&lid], steps);
                    arg_vals[i] = v;
                    restores.push((lid, parents));
                }
                let dst = self.fresh_val();
                let mut_out_tys = self
                    .fn_mut_param_tys
                    .get(callee.0 as usize)
                    .cloned()
                    .unwrap_or_default();
                let mut mut_outs = Vec::with_capacity(mut_out_tys.len());
                for mty in mut_out_tys {
                    mut_outs.push((self.fresh_val(), mty));
                }
                self.emit_raw(IrInst::Call {
                    dst,
                    mut_outs: mut_outs.clone(),
                    callee_idx: callee.0 as usize,
                    callee_name: callee_name.clone(),
                    args: arg_vals,
                    ret_ty: ty.clone(),
                });
                for ((lid, parents), (new_val, _)) in restores.into_iter().zip(mut_outs) {
                    let root = self.restore_place(new_val, parents);
                    self.env.insert(lid, root);
                }
                if ty == IrType::Never {
                    self.terminate(IrTerminator::Unreachable);
                    None
                } else {
                    Some(dst)
                }
            }
            HirExprKind::CallIntrinsic { intrinsic, args } => {
                let mut arg_vals = Vec::with_capacity(args.len());
                let mut arg_tys = Vec::with_capacity(args.len());
                for a in args {
                    arg_tys.push(lower_type(&a.ty));
                    arg_vals.push(self.lower_expr(a)?);
                }
                let dst = self.fresh_val();
                let res = self.emit(IrInst::CallIntrinsic {
                    dst,
                    intrinsic: *intrinsic,
                    args: arg_vals,
                    arg_tys,
                    ret_ty: ty.clone(),
                });
                if matches!(intrinsic, Intrinsic::Panic | Intrinsic::IoExit) || ty == IrType::Never
                {
                    self.terminate(IrTerminator::Unreachable);
                    None
                } else {
                    Some(res)
                }
            }
            HirExprKind::Block(b) => self.lower_block(b),
            HirExprKind::If {
                cond,
                then_block,
                else_branch,
            } => self.lower_if(cond, then_block, else_branch.as_deref(), &ty),
            HirExprKind::MatchChecked {
                scrutinee,
                ok_binding,
                ok_body,
                overflow_body,
            } => self.lower_match_checked(scrutinee, ok_binding.as_ref(), ok_body, overflow_body, &ty),
            HirExprKind::MatchVariant {
                scrutinee,
                arms,
                default_arm,
            } => self.lower_match_variant(scrutinee, arms, default_arm.as_ref(), &ty),
            HirExprKind::MatchNullable {
                scrutinee,
                null_body,
                some_binding,
                some_body,
            } => self.lower_match_nullable(scrutinee, null_body, some_binding.as_ref(), some_body, &ty),
            HirExprKind::MatchScalar {
                scrutinee,
                arms,
                default_arm,
            } => self.lower_match_scalar(scrutinee, arms, default_arm.as_ref(), &ty),
            HirExprKind::Match { scrutinee, arms } => self.lower_match_general(scrutinee, arms, &ty),
            HirExprKind::Loop { body } => {
                let mut mutated = BTreeSet::new();
                collect_assigned_in_block(body, &mut mutated);
                let mutated_locals: Vec<LocalId> = mutated
                    .into_iter()
                    .filter(|id| self.env.contains_key(id))
                    .collect();

                let header_bb = self.new_block();
                let exit_bb = self.new_block();

                let init_args: Vec<ValueId> =
                    mutated_locals.iter().map(|id| self.env[id]).collect();
                self.terminate(IrTerminator::Jump {
                    target: header_bb,
                    args: init_args,
                });

                self.switch_to(header_bb);
                for &id in &mutated_locals {
                    let lty = self.local_tys[&id].clone();
                    let pv = self.add_block_param(header_bb, lty);
                    self.env.insert(id, pv);
                }

                // Exit block params are ordered `[result_val?, mutated_locals...]` to match `Break`.
                let res_param = if ty.has_runtime_repr() {
                    Some(self.add_block_param(exit_bb, ty.clone()))
                } else {
                    None
                };
                let mut exit_mut_params = Vec::with_capacity(mutated_locals.len());
                for &id in &mutated_locals {
                    let lty = self.local_tys[&id].clone();
                    exit_mut_params.push(self.add_block_param(exit_bb, lty));
                }

                self.loops.push(LoopTarget {
                    continue_bb: header_bb,
                    break_bb: exit_bb,
                    mutated_locals: mutated_locals.clone(),
                    result_ty: ty.clone(),
                    exit_reached: false,
                });

                let _ = self.lower_block(body);
                if !self.terminated {
                    let back_args: Vec<ValueId> =
                        mutated_locals.iter().map(|id| self.env[id]).collect();
                    self.terminate(IrTerminator::Jump {
                        target: header_bb,
                        args: back_args,
                    });
                }

                let target = self.loops.pop().unwrap();
                if target.exit_reached {
                    self.switch_to(exit_bb);
                    for (id, pv) in mutated_locals.into_iter().zip(exit_mut_params) {
                        self.env.insert(id, pv);
                    }
                    if let Some(rv) = res_param {
                        Some(rv)
                    } else {
                        Some(self.emit_unit())
                    }
                } else {
                    // No `break` reached `exit_bb`; the loop diverges (`Never`) and `exit_bb` is pruned.
                    self.terminated = true;
                    None
                }
            }
            HirExprKind::Break { value } => {
                let break_val = match value {
                    Some(v) => Some(self.lower_expr(v)?),
                    None => None,
                };
                let (break_bb, args) = {
                    let target = self.loops.last_mut().expect("break verified inside loop");
                    target.exit_reached = true;
                    let mut args = Vec::new();
                    if target.result_ty.has_runtime_repr() {
                        args.push(break_val.expect("non-unit loop break must carry value"));
                    }
                    for id in &target.mutated_locals {
                        args.push(self.env[id]);
                    }
                    (target.break_bb, args)
                };
                self.terminate(IrTerminator::Jump {
                    target: break_bb,
                    args,
                });
                None
            }
            HirExprKind::Continue => {
                let (continue_bb, args) = {
                    let target = self.loops.last().expect("continue verified inside loop");
                    let args: Vec<ValueId> =
                        target.mutated_locals.iter().map(|id| self.env[id]).collect();
                    (target.continue_bb, args)
                };
                self.terminate(IrTerminator::Jump {
                    target: continue_bb,
                    args,
                });
                None
            }
            HirExprKind::Return { value } => {
                let rv = match value {
                    Some(v) => {
                        let lowered = self.lower_expr(v)?;
                        if self.fn_ret_ty == IrType::Unit {
                            None
                        } else {
                            Some(lowered)
                        }
                    }
                    None => None,
                };
                let mut_outs = self.current_mut_outs();
                self.terminate(IrTerminator::Return { val: rv, mut_outs });
                None
            }
        }
    }

    /// Widens a narrower `Variant` or `CheckedOverflow` into a target `Variant` supertype.
    ///
    /// Dispatches on the source tag, extracts any runtime-represented payloads, and rebuilds
    /// the corresponding target tag index into a shared merge block parameter. Returns `src_v`
    /// directly when the types are already identical.
    fn lower_widen_variant(
        &mut self,
        src_v: ValueId,
        src_ty: &IrType,
        dst_ty: &IrType,
    ) -> Option<ValueId> {
        if src_ty == dst_ty {
            return Some(src_v);
        }
        let merge_bb = self.new_block();
        let res_param = self.add_block_param(merge_bb, dst_ty.clone());

        match src_ty {
            IrType::CheckedOverflow(inner) => {
                let is_ok_dst = self.fresh_val();
                let is_ok = self.emit(IrInst::CheckedIsOk {
                    dst: is_ok_dst,
                    val: src_v,
                });
                let ok_bb = self.new_block();
                let ov_bb = self.new_block();
                self.terminate(IrTerminator::BrIf {
                    cond: is_ok,
                    then_bb: ok_bb,
                    then_args: Vec::new(),
                    else_bb: ov_bb,
                    else_args: Vec::new(),
                });

                self.switch_to(ok_bb);
                let unwrap_dst = self.fresh_val();
                let payload = self.emit(IrInst::CheckedUnwrap {
                    dst: unwrap_dst,
                    inner_ty: (**inner).clone(),
                    val: src_v,
                });
                let ok_idx = dst_ty.variant_tag_index("Ok").unwrap_or(0);
                let ok_var = self.emit_variant_ctor(
                    dst_ty.clone(),
                    ok_idx,
                    vec![(payload, (**inner).clone())],
                );
                self.terminate(IrTerminator::Jump {
                    target: merge_bb,
                    args: vec![ok_var],
                });

                self.switch_to(ov_bb);
                let ov_idx = dst_ty.variant_tag_index("Overflow").unwrap_or(1);
                let ov_var = self.emit_variant_ctor(dst_ty.clone(), ov_idx, Vec::new());
                self.terminate(IrTerminator::Jump {
                    target: merge_bb,
                    args: vec![ov_var],
                });

                self.switch_to(merge_bb);
                Some(res_param)
            }
            IrType::Variant(src_arms) => {
                let tag_dst = self.fresh_val();
                let tag_v = self.emit(IrInst::VariantTag {
                    dst: tag_dst,
                    ty: src_ty.clone(),
                    val: src_v,
                });
                for (src_idx, (tag_name, payload_tys)) in src_arms.iter().enumerate() {
                    let c_dst = self.fresh_val();
                    let c_val = self.emit(IrInst::ConstUint {
                        dst: c_dst,
                        ty: IrType::Int(IntKind::U8),
                        val: src_idx as u128,
                    });
                    let eq_dst = self.fresh_val();
                    let eq = self.emit(IrInst::Cmp {
                        dst: eq_dst,
                        op: IrCmpOp::Eq,
                        ty: IrType::Int(IntKind::U8),
                        lhs: tag_v,
                        rhs: c_val,
                    });
                    let arm_bb = self.new_block();
                    let next_bb = self.new_block();
                    self.terminate(IrTerminator::BrIf {
                        cond: eq,
                        then_bb: arm_bb,
                        then_args: Vec::new(),
                        else_bb: next_bb,
                        else_args: Vec::new(),
                    });

                    self.switch_to(arm_bb);
                    let dst_idx = dst_ty.variant_tag_index(tag_name).unwrap_or(0);
                    let mut p_vals = Vec::with_capacity(payload_tys.len());
                    for (p_idx, pty) in payload_tys.iter().enumerate() {
                        let pv = if pty.has_runtime_repr() {
                            let p_dst = self.fresh_val();
                            self.emit(IrInst::VariantPayload {
                                dst: p_dst,
                                variant_ty: src_ty.clone(),
                                tag_idx: src_idx as u8,
                                payload_idx: p_idx,
                                payload_ty: pty.clone(),
                                val: src_v,
                            })
                        } else {
                            self.emit_unit()
                        };
                        p_vals.push((pv, pty.clone()));
                    }
                    let widened = self.emit_variant_ctor(dst_ty.clone(), dst_idx, p_vals);
                    self.terminate(IrTerminator::Jump {
                        target: merge_bb,
                        args: vec![widened],
                    });

                    self.switch_to(next_bb);
                }
                self.terminate(IrTerminator::Unreachable);
                self.switch_to(merge_bb);
                Some(res_param)
            }
            _ => Some(src_v),
        }
    }

    /// Narrows a wider `Variant` scrutinee to a subset `Variant` type (after earlier `match` arms
    /// have already eliminated the excluded tags).
    ///
    /// Remaps each surviving tag index from `src_ty`'s layout to `dst_ty`'s compact tag indices
    /// and merges them into a single SSA result value.
    fn lower_narrow_variant(
        &mut self,
        src_v: ValueId,
        src_ty: &IrType,
        dst_ty: &IrType,
    ) -> ValueId {
        if src_ty == dst_ty {
            return src_v;
        }
        let IrType::Variant(dst_arms) = dst_ty else {
            return src_v;
        };
        let merge_bb = self.new_block();
        let res_param = self.add_block_param(merge_bb, dst_ty.clone());

        let tag_dst = self.fresh_val();
        let tag_v = self.emit(IrInst::VariantTag {
            dst: tag_dst,
            ty: src_ty.clone(),
            val: src_v,
        });

        for (dst_idx, (tag_name, dst_payload_tys)) in dst_arms.iter().enumerate() {
            let Some(src_idx) = src_ty.variant_tag_index(tag_name) else {
                continue;
            };
            let c_dst = self.fresh_val();
            let c_val = self.emit(IrInst::ConstUint {
                dst: c_dst,
                ty: IrType::Int(IntKind::U8),
                val: src_idx as u128,
            });
            let eq_dst = self.fresh_val();
            let eq = self.emit(IrInst::Cmp {
                dst: eq_dst,
                op: IrCmpOp::Eq,
                ty: IrType::Int(IntKind::U8),
                lhs: tag_v,
                rhs: c_val,
            });
            let arm_bb = self.new_block();
            let next_bb = self.new_block();
            self.terminate(IrTerminator::BrIf {
                cond: eq,
                then_bb: arm_bb,
                then_args: Vec::new(),
                else_bb: next_bb,
                else_args: Vec::new(),
            });

            self.switch_to(arm_bb);
            let mut p_vals = Vec::with_capacity(dst_payload_tys.len());
            for (p_idx, pty) in dst_payload_tys.iter().enumerate() {
                let pv = if pty.has_runtime_repr() {
                    let p_dst = self.fresh_val();
                    self.emit(IrInst::VariantPayload {
                        dst: p_dst,
                        variant_ty: src_ty.clone(),
                        tag_idx: src_idx,
                        payload_idx: p_idx,
                        payload_ty: pty.clone(),
                        val: src_v,
                    })
                } else {
                    self.emit_unit()
                };
                p_vals.push((pv, pty.clone()));
            }
            let narrowed = self.emit_variant_ctor(dst_ty.clone(), dst_idx as u8, p_vals);
            self.terminate(IrTerminator::Jump {
                target: merge_bb,
                args: vec![narrowed],
            });

            self.switch_to(next_bb);
        }
        self.terminate(IrTerminator::Unreachable);
        self.switch_to(merge_bb);
        res_param
    }

    /// Walks a rooted place expression (`x.a[i].b`) and returns its projections outermost-first,
    /// evaluating any index expressions immediately so all arguments execute left-to-right before
    /// [`Self::split_place`] moves anything out of a `Vec`.
    ///
    /// Returns `None` if evaluation of an index expression terminates control flow or if the
    /// expression is not rooted at a local binding.
    fn projections(&mut self, mut place: &HirExpr) -> Option<Vec<Projection>> {
        let mut path = vec![];
        loop {
            match &place.kind {
                HirExprKind::FieldAccess { receiver, .. }
                | HirExprKind::TupleIndex { receiver, .. }
                | HirExprKind::Index { receiver, .. } => {
                    path.push(place);
                    place = receiver;
                }
                HirExprKind::Local(..) => break,
                _ => return None,
            }
        }
        let mut steps = vec![];
        for p in path.into_iter().rev() {
            steps.push(match &p.kind {
                HirExprKind::FieldAccess {
                    receiver,
                    field_index: index,
                    ..
                }
                | HirExprKind::TupleIndex { receiver, index } => {
                    Projection::Field(lower_type(&receiver.ty), *index)
                }
                HirExprKind::Index { receiver, index } => Projection::Index(
                    lower_type(&receiver.ty),
                    self.lower_expr(index)?,
                    lower_type(&index.ty),
                    lower_type(&p.ty),
                ),
                _ => unreachable!(),
            });
        }
        Some(steps)
    }

    /// Deconstructs an owned container value along `steps`, returning the extracted leaf value
    /// and a stack of [`Parent`] frames used by [`Self::restore_place`] to rebuild the root.
    fn split_place(
        &mut self,
        mut value: ValueId,
        steps: Vec<Projection>,
    ) -> (ValueId, Vec<Parent>) {
        let mut parents = vec![];
        for step in steps {
            match step {
                Projection::Field(ty, index) => {
                    let fields = if let IrType::Tuple(ts) = &ty {
                        ts.clone()
                    } else {
                        self.record_field_tys(&ty)
                    };
                    let mut parts = vec![];
                    for (i, t) in fields.into_iter().enumerate() {
                        let dst = self.fresh_val();
                        let v = if !t.has_runtime_repr() {
                            self.emit_unit()
                        } else if matches!(ty, IrType::Tuple(_)) {
                            self.emit(IrInst::TupleField {
                                dst,
                                val: value,
                                container_ty: ty.clone(),
                                index: i,
                                elem_ty: t.clone(),
                            })
                        } else {
                            self.emit(IrInst::RecordField {
                                dst,
                                val: value,
                                container_ty: ty.clone(),
                                field_idx: i,
                                field_ty: t.clone(),
                            })
                        };
                        parts.push((v, t));
                    }
                    value = parts[index].0;
                    parents.push(Parent::Product(ty, index, parts));
                }
                Projection::Index(ty, i, it, elem) => {
                    let dst = self.fresh_val();
                    if matches!(ty, IrType::DynArray(_)) {
                        let new_recv = self.fresh_val();
                        self.emit_raw(IrInst::MutMethod {
                            dst,
                            new_recv,
                            op: MutMethodOp::DynArrayTake,
                            receiver: value,
                            recv_ty: ty.clone(),
                            args: vec![i],
                            arg_tys: vec![it.clone()],
                            ret_ty: elem.clone(),
                        });
                        value = new_recv;
                    } else {
                        self.emit(IrInst::IndexRead {
                            dst,
                            receiver: value,
                            recv_ty: ty.clone(),
                            index: i,
                            idx_ty: it.clone(),
                            elem_ty: elem.clone(),
                        });
                    }
                    parents.push(Parent::Index(value, ty, i, it, elem));
                    value = dst;
                }
            }
        }
        (value, parents)
    }

    /// Reassembles an owning root container from innermost to outermost using the [`Parent`]
    /// frames saved by [`Self::split_place`], installing the updated leaf `value`.
    fn restore_place(&mut self, mut value: ValueId, parents: Vec<Parent>) -> ValueId {
        for parent in parents.into_iter().rev() {
            value = match parent {
                Parent::Product(ty, i, mut fields) => {
                    fields[i].0 = value;
                    if matches!(ty, IrType::Tuple(_)) {
                        let dst = self.fresh_val();
                        self.emit(IrInst::MakeTuple {
                            dst,
                            ty,
                            elems: fields,
                        })
                    } else {
                        self.emit_record_ctor(ty, fields)
                    }
                }
                Parent::Index(receiver, recv_ty, index, idx_ty, val_ty) => {
                    let new_recv = self.fresh_val();
                    if matches!(recv_ty, IrType::DynArray(_)) {
                        let dst = self.fresh_val();
                        self.emit_raw(IrInst::MutMethod {
                            dst,
                            new_recv,
                            op: MutMethodOp::DynArrayRestore,
                            receiver,
                            recv_ty,
                            args: vec![index, value],
                            arg_tys: vec![idx_ty, val_ty],
                            ret_ty: IrType::Unit,
                        });
                    } else {
                        self.emit_raw(IrInst::IndexWrite {
                            new_recv,
                            receiver,
                            recv_ty,
                            index,
                            idx_ty,
                            val: value,
                            val_ty,
                        });
                    }
                    new_recv
                }
            };
        }
        value
    }

    /// Recursively rebuilds a record/tuple/index path for `FieldAssign` (`a.b.c = leaf_v`),
    /// ordering unmodified sibling reads immediately before `AllocBoxedRecord` so FBIP reuses
    /// cells in-place.
    fn rebuild_field_path(
        &mut self,
        cur_val: ValueId,
        path: &[HirFieldStep],
        step_indices: &[Option<(ValueId, IrType)>],
        leaf_v: ValueId,
    ) -> ValueId {
        match &path[0] {
            HirFieldStep::Field {
                index,
                container_ty,
                field_ty,
                ..
            } => {
                let ir_container = lower_type(container_ty);
                let ir_field_ty = lower_type(field_ty);
                let new_child = if path.len() == 1 {
                    leaf_v
                } else {
                    let cur_child = if ir_field_ty.has_runtime_repr() {
                        let dst = self.fresh_val();
                        self.emit(IrInst::RecordField {
                            dst,
                            val: cur_val,
                            container_ty: ir_container.clone(),
                            field_idx: *index,
                            field_ty: ir_field_ty,
                        })
                    } else {
                        self.emit_unit()
                    };
                    self.rebuild_field_path(cur_child, &path[1..], &step_indices[1..], leaf_v)
                };
                let field_tys = self.record_field_tys(&ir_container);
                let mut fvals = Vec::with_capacity(field_tys.len());
                for (i, fty) in field_tys.into_iter().enumerate() {
                    let fv = if i == *index {
                        new_child
                    } else if fty.has_runtime_repr() {
                        let dst = self.fresh_val();
                        self.emit(IrInst::RecordField {
                            dst,
                            val: cur_val,
                            container_ty: ir_container.clone(),
                            field_idx: i,
                            field_ty: fty.clone(),
                        })
                    } else {
                        self.emit_unit()
                    };
                    fvals.push((fv, fty));
                }
                self.emit_record_ctor(ir_container, fvals)
            }
            HirFieldStep::TupleIndex {
                index,
                container_ty,
                elem_ty,
            } => {
                let ir_container = lower_type(container_ty);
                let ir_elem_ty = lower_type(elem_ty);
                let new_child = if path.len() == 1 {
                    leaf_v
                } else {
                    let cur_child = if ir_elem_ty.has_runtime_repr() {
                        let dst = self.fresh_val();
                        self.emit(IrInst::TupleField {
                            dst,
                            val: cur_val,
                            container_ty: ir_container.clone(),
                            index: *index,
                            elem_ty: ir_elem_ty,
                        })
                    } else {
                        self.emit_unit()
                    };
                    self.rebuild_field_path(cur_child, &path[1..], &step_indices[1..], leaf_v)
                };
                let elem_tys = match &ir_container {
                    IrType::Tuple(ts) => ts.clone(),
                    _ => Vec::new(),
                };
                let mut evals = Vec::with_capacity(elem_tys.len());
                for (i, ety) in elem_tys.into_iter().enumerate() {
                    let ev = if i == *index {
                        new_child
                    } else if ety.has_runtime_repr() {
                        let dst = self.fresh_val();
                        self.emit(IrInst::TupleField {
                            dst,
                            val: cur_val,
                            container_ty: ir_container.clone(),
                            index: i,
                            elem_ty: ety.clone(),
                        })
                    } else {
                        self.emit_unit()
                    };
                    evals.push((ev, ety));
                }
                let dst = self.fresh_val();
                self.emit(IrInst::MakeTuple {
                    dst,
                    ty: ir_container,
                    elems: evals,
                })
            }
            HirFieldStep::Index {
                container_ty,
                elem_ty,
                ..
            } => {
                let ir_container = lower_type(container_ty);
                let ir_elem_ty = lower_type(elem_ty);
                let (idx_v, idx_ty) = step_indices[0].clone().expect("missing index value");
                let new_child = if path.len() == 1 {
                    leaf_v
                } else {
                    let dst = self.fresh_val();
                    let cur_child = self.emit(IrInst::IndexRead {
                        dst,
                        receiver: cur_val,
                        recv_ty: ir_container.clone(),
                        index: idx_v,
                        idx_ty: idx_ty.clone(),
                        elem_ty: ir_elem_ty.clone(),
                    });
                    self.rebuild_field_path(cur_child, &path[1..], &step_indices[1..], leaf_v)
                };
                let new_recv = self.fresh_val();
                self.emit_raw(IrInst::IndexWrite {
                    new_recv,
                    receiver: cur_val,
                    recv_ty: ir_container,
                    index: idx_v,
                    idx_ty,
                    val: new_child,
                    val_ty: ir_elem_ty,
                });
                new_recv
            }
        }
    }

    /// Lowers postfix `expr?` on `[#Ok(T) | ..r]` (or `CheckedOverflow(T)`):
    /// unwraps `#Ok(v)` into the continuation block and returns any other tag early
    /// (forwarding its payloads into `ret_ty` when the source and return variants differ).
    fn lower_try_expr(
        &mut self,
        scrut_v: ValueId,
        src_ty: &IrType,
        ok_ty: &IrType,
        ret_ty: &IrType,
    ) -> Option<ValueId> {
        let ok_bb = self.new_block();
        let err_bb = self.new_block();

        match src_ty {
            IrType::CheckedOverflow(_) => {
                let is_ok_dst = self.fresh_val();
                let is_ok = self.emit(IrInst::CheckedIsOk {
                    dst: is_ok_dst,
                    val: scrut_v,
                });
                self.terminate(IrTerminator::BrIf {
                    cond: is_ok,
                    then_bb: ok_bb,
                    then_args: Vec::new(),
                    else_bb: err_bb,
                    else_args: Vec::new(),
                });

                self.switch_to(err_bb);
                let ret_val = match ret_ty {
                    IrType::CheckedOverflow(_) => scrut_v,
                    IrType::Variant(_) => {
                        let ov_idx = ret_ty.variant_tag_index("Overflow").unwrap_or(0);
                        self.emit_variant_ctor(ret_ty.clone(), ov_idx, Vec::new())
                    }
                    _ => scrut_v,
                };
                let mut_outs = self.current_mut_outs();
                self.terminate(IrTerminator::Return {
                    val: Some(ret_val),
                    mut_outs,
                });

                self.switch_to(ok_bb);
                let unwrap_dst = self.fresh_val();
                Some(self.emit(IrInst::CheckedUnwrap {
                    dst: unwrap_dst,
                    inner_ty: ok_ty.clone(),
                    val: scrut_v,
                }))
            }
            IrType::Variant(src_arms) => {
                let ok_idx = src_ty.variant_tag_index("Ok").unwrap_or(0);
                let tag_dst = self.fresh_val();
                let tag_v = self.emit(IrInst::VariantTag {
                    dst: tag_dst,
                    ty: src_ty.clone(),
                    val: scrut_v,
                });
                let c_dst = self.fresh_val();
                let ok_const = self.emit(IrInst::ConstUint {
                    dst: c_dst,
                    ty: IrType::Int(IntKind::U8),
                    val: ok_idx as u128,
                });
                let eq_dst = self.fresh_val();
                let is_ok = self.emit(IrInst::Cmp {
                    dst: eq_dst,
                    op: IrCmpOp::Eq,
                    ty: IrType::Int(IntKind::U8),
                    lhs: tag_v,
                    rhs: ok_const,
                });
                self.terminate(IrTerminator::BrIf {
                    cond: is_ok,
                    then_bb: ok_bb,
                    then_args: Vec::new(),
                    else_bb: err_bb,
                    else_args: Vec::new(),
                });

                // Error path: forward every non-`Ok` tag into `ret_ty` and return early.
                self.switch_to(err_bb);
                if src_ty == ret_ty {
                    let mut_outs = self.current_mut_outs();
                    self.terminate(IrTerminator::Return {
                        val: Some(scrut_v),
                        mut_outs,
                    });
                } else {
                    for (src_idx, (tag_name, payload_tys)) in src_arms.iter().enumerate() {
                        if tag_name == "Ok" {
                            continue;
                        }
                        let c2_dst = self.fresh_val();
                        let c2 = self.emit(IrInst::ConstUint {
                            dst: c2_dst,
                            ty: IrType::Int(IntKind::U8),
                            val: src_idx as u128,
                        });
                        let eq2_dst = self.fresh_val();
                        let eq2 = self.emit(IrInst::Cmp {
                            dst: eq2_dst,
                            op: IrCmpOp::Eq,
                            ty: IrType::Int(IntKind::U8),
                            lhs: tag_v,
                            rhs: c2,
                        });
                        let fwd_bb = self.new_block();
                        let next_bb = self.new_block();
                        self.terminate(IrTerminator::BrIf {
                            cond: eq2,
                            then_bb: fwd_bb,
                            then_args: Vec::new(),
                            else_bb: next_bb,
                            else_args: Vec::new(),
                        });

                        self.switch_to(fwd_bb);
                        let mut p_vals = Vec::with_capacity(payload_tys.len());
                        for (p_idx, pty) in payload_tys.iter().enumerate() {
                            let pv = if pty.has_runtime_repr() {
                                let p_dst = self.fresh_val();
                                self.emit(IrInst::VariantPayload {
                                    dst: p_dst,
                                    variant_ty: src_ty.clone(),
                                    tag_idx: src_idx as u8,
                                    payload_idx: p_idx,
                                    payload_ty: pty.clone(),
                                    val: scrut_v,
                                })
                            } else {
                                self.emit_unit()
                            };
                            p_vals.push((pv, pty.clone()));
                        }
                        let dst_idx = ret_ty.variant_tag_index(tag_name).unwrap_or(0);
                        let fwd_val = self.emit_variant_ctor(ret_ty.clone(), dst_idx, p_vals);
                        let mut_outs = self.current_mut_outs();
                        self.terminate(IrTerminator::Return {
                            val: Some(fwd_val),
                            mut_outs,
                        });

                        self.switch_to(next_bb);
                    }
                    self.terminate(IrTerminator::Unreachable);
                }

                // Ok path: extract payload of `#Ok(T)`.
                self.switch_to(ok_bb);
                // Zero-sized products still carry a static type at call sites.
                // The backend omits their payload bytes, not the IR projection.
                if !matches!(ok_ty, IrType::Unit | IrType::Never) {
                    let p_dst = self.fresh_val();
                    Some(self.emit(IrInst::VariantPayload {
                        dst: p_dst,
                        variant_ty: src_ty.clone(),
                        tag_idx: ok_idx,
                        payload_idx: 0,
                        payload_ty: ok_ty.clone(),
                        val: scrut_v,
                    }))
                } else {
                    Some(self.emit_unit())
                }
            }
            _ => Some(self.emit_unit()),
        }
    }

    /// Lowers a flat single-tag variant `match` as a chain of tag comparisons followed by an
    /// optional default arm, merging all live arm exits through [`Self::merge_multi_branches`].
    fn lower_match_variant(
        &mut self,
        scrutinee: &HirExpr,
        arms: &[HirVariantArm],
        default_arm: Option<&(Option<(LocalId, String)>, Box<HirExpr>)>,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let scrut_ty = lower_type(&scrutinee.ty);
        let scrut_v = self.lower_expr(scrutinee)?;
        let tag_dst = self.fresh_val();
        let tag_v = self.emit(IrInst::VariantTag {
            dst: tag_dst,
            ty: scrut_ty.clone(),
            val: scrut_v,
        });

        let env_before = self.env.clone();
        let mut exits: Vec<(usize, Option<ValueId>, HashMap<LocalId, ValueId>)> = Vec::new();

        for arm in arms {
            let tag_idx = scrut_ty.variant_tag_index(&arm.tag).unwrap_or(0);
            let c_dst = self.fresh_val();
            let c_val = self.emit(IrInst::ConstUint {
                dst: c_dst,
                ty: IrType::Int(IntKind::U8),
                val: tag_idx as u128,
            });
            let eq_dst = self.fresh_val();
            let eq = self.emit(IrInst::Cmp {
                dst: eq_dst,
                op: IrCmpOp::Eq,
                ty: IrType::Int(IntKind::U8),
                lhs: tag_v,
                rhs: c_val,
            });
            let arm_bb = self.new_block();
            let next_bb = self.new_block();
            self.terminate(IrTerminator::BrIf {
                cond: eq,
                then_bb: arm_bb,
                then_args: Vec::new(),
                else_bb: next_bb,
                else_args: Vec::new(),
            });

            self.switch_to(arm_bb);
            self.env = env_before.clone();
            if let Some((id, _, pty)) = &arm.binding {
                let ir_pty = lower_type(pty);
                let p_val = if ir_pty.has_runtime_repr() {
                    let p_dst = self.fresh_val();
                    self.emit(IrInst::VariantPayload {
                        dst: p_dst,
                        variant_ty: scrut_ty.clone(),
                        tag_idx,
                        payload_idx: 0,
                        payload_ty: ir_pty.clone(),
                        val: scrut_v,
                    })
                } else {
                    self.emit_unit()
                };
                self.local_tys.insert(*id, ir_pty);
                self.env.insert(*id, p_val);
            }
            let body_val = self.lower_expr(&arm.body);
            if !self.terminated {
                exits.push((self.cur_bb, body_val, self.env.clone()));
            }

            self.switch_to(next_bb);
            self.env = env_before.clone();
        }

        if let Some((bind, body)) = default_arm {
            if let Some((id, _)) = bind {
                self.local_tys.insert(*id, scrut_ty.clone());
                self.env.insert(*id, scrut_v);
            }
            let body_val = self.lower_expr(body);
            if !self.terminated {
                exits.push((self.cur_bb, body_val, self.env.clone()));
            }
        } else {
            self.terminate(IrTerminator::Unreachable);
        }

        self.merge_multi_branches(env_before, exits, result_ty)
    }

    /// Lowers general Sprint 3 `match` expressions (nested patterns, records, tuples, arrays,
    /// nominals, or-patterns, guards, and open-variant row narrowing) into Perceus SSA blocks.
    ///
    /// When an arm guard mutates outer locals, pattern-match failure routes through a trampoline
    /// forwarding pre-guard SSA values while guard failure forwards post-guard values to the
    /// next arm header.
    fn lower_match_general(
        &mut self,
        scrutinee: &HirExpr,
        arms: &[HirMatchArm],
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let scrut_ty = lower_type(&scrutinee.ty);
        let scrut_v = self.lower_expr(scrutinee)?;
        let env_orig = self.env.clone();
        let mut env_cur = env_orig.clone();
        let mut exits: Vec<(usize, Option<ValueId>, HashMap<LocalId, ValueId>)> = Vec::new();

        for arm in arms {
            let mut guard_muts: Vec<LocalId> = Vec::new();
            if let Some(g) = &arm.guard {
                let mut set = BTreeSet::new();
                collect_assigned_in_expr(g, &mut set);
                guard_muts = set
                    .into_iter()
                    .filter(|id| env_cur.contains_key(id))
                    .collect();
            }

            let next_arm_bb = self.new_block();
            let mut next_arm_params = Vec::with_capacity(guard_muts.len());
            for &id in &guard_muts {
                let lty = self.local_tys[&id].clone();
                next_arm_params.push(self.add_block_param(next_arm_bb, lty));
            }

            // If the guard can mutate outer locals, pattern-fail routes through a tiny trampoline
            // that forwards pre-guard SSA values to `next_arm_bb` while guard-fail forwards post-guard values.
            let pat_fail_bb = if guard_muts.is_empty() {
                next_arm_bb
            } else {
                self.new_block()
            };

            self.env = env_cur.clone();
            self.lower_pattern(&arm.pattern, scrut_v, &scrut_ty, pat_fail_bb);

            if !self.terminated {
                if let Some(guard) = &arm.guard {
                    let g_val = self.lower_expr(guard);
                    if !self.terminated {
                        let gv = g_val.unwrap();
                        let body_bb = self.new_block();
                        let fail_args: Vec<ValueId> =
                            guard_muts.iter().map(|id| self.env[id]).collect();
                        self.terminate(IrTerminator::BrIf {
                            cond: gv,
                            then_bb: body_bb,
                            then_args: Vec::new(),
                            else_bb: next_arm_bb,
                            else_args: fail_args,
                        });
                        self.switch_to(body_bb);
                    }
                }
                if !self.terminated {
                    let body_val = self.lower_expr(&arm.body);
                    if !self.terminated {
                        exits.push((self.cur_bb, body_val, self.env.clone()));
                    }
                }
            }

            if !guard_muts.is_empty() {
                self.switch_to(pat_fail_bb);
                let pre_args: Vec<ValueId> = guard_muts.iter().map(|id| env_cur[id]).collect();
                self.terminate(IrTerminator::Jump {
                    target: next_arm_bb,
                    args: pre_args,
                });
            }

            self.switch_to(next_arm_bb);
            for (id, pv) in guard_muts.into_iter().zip(next_arm_params) {
                env_cur.insert(id, pv);
            }
            self.env = env_cur.clone();
        }

        // Maranget exhaustiveness guarantees the fallthrough block is unreachable.
        self.terminate(IrTerminator::Unreachable);
        self.merge_multi_branches(env_orig, exits, result_ty)
    }

    /// Emits pattern-matching checks and bindings against `val: val_ty`, branching to `fail_bb`
    /// on mismatch and leaving the builder positioned at the matched continuation block.
    ///
    /// Handles wildcards, row-narrowing bindings, literals, nullables, variants/`CheckedOverflow`,
    /// nominal ADTs (fast-pathed without `UnwrapNominal`), records (synthesizing `null`/`MakeSome`
    /// for optional fields), tuples, arrays (with rest slicing), and `Or` patterns merged via
    /// block parameters.
    fn lower_pattern(
        &mut self,
        pat: &HirPattern,
        val: ValueId,
        val_ty: &IrType,
        fail_bb: BlockId,
    ) {
        if self.terminated {
            return;
        }
        match &pat.kind {
            HirPatternKind::Wildcard | HirPatternKind::UnitLit => {}
            HirPatternKind::Binding { id, narrow_to, .. } => {
                if let Some(nt) = narrow_to {
                    let target_ir = lower_type(nt);
                    let narrowed = self.lower_narrow_variant(val, val_ty, &target_ir);
                    self.local_tys.insert(*id, target_ir);
                    self.env.insert(*id, narrowed);
                } else {
                    self.local_tys.insert(*id, val_ty.clone());
                    self.env.insert(*id, val);
                }
            }
            HirPatternKind::BoolLit(b) => {
                let cond = if *b {
                    val
                } else {
                    let d = self.fresh_val();
                    self.emit(IrInst::Unary {
                        dst: d,
                        op: IrUnaryOp::Not,
                        ty: IrType::Bool,
                        operand: val,
                        checked: false,
                    })
                };
                let ok_bb = self.new_block();
                self.terminate(IrTerminator::BrIf {
                    cond,
                    then_bb: ok_bb,
                    then_args: Vec::new(),
                    else_bb: fail_bb,
                    else_args: Vec::new(),
                });
                self.switch_to(ok_bb);
            }
            HirPatternKind::IntLit(v) => {
                let c_dst = self.fresh_val();
                let lit = self.emit(IrInst::ConstInt {
                    dst: c_dst,
                    ty: val_ty.clone(),
                    val: *v,
                });
                self.emit_pat_eq_check(val, lit, val_ty, fail_bb);
            }
            HirPatternKind::UintLit(v) => {
                let c_dst = self.fresh_val();
                let lit = self.emit(IrInst::ConstUint {
                    dst: c_dst,
                    ty: val_ty.clone(),
                    val: *v,
                });
                self.emit_pat_eq_check(val, lit, val_ty, fail_bb);
            }
            HirPatternKind::FloatLit(v) => {
                let c_dst = self.fresh_val();
                let lit = self.emit(IrInst::ConstFloat {
                    dst: c_dst,
                    ty: val_ty.clone(),
                    val: *v,
                });
                self.emit_pat_eq_check(val, lit, val_ty, fail_bb);
            }
            HirPatternKind::CharLit(c) => {
                let c_dst = self.fresh_val();
                let lit = self.emit(IrInst::ConstChar { dst: c_dst, val: *c });
                self.emit_pat_eq_check(val, lit, val_ty, fail_bb);
            }
            HirPatternKind::StrLit(s) => {
                let str_id = self.intern_string(s);
                let c_dst = self.fresh_val();
                let lit = self.emit(IrInst::ConstStr { dst: c_dst, str_id });
                self.emit_pat_eq_check(val, lit, val_ty, fail_bb);
            }
            HirPatternKind::NullLit => {
                let inner_ty = match val_ty {
                    IrType::Nullable(i) => (**i).clone(),
                    other => other.clone(),
                };
                let is_some_dst = self.fresh_val();
                let is_some = self.emit(IrInst::NullableIsSome {
                    dst: is_some_dst,
                    inner_ty,
                    val,
                });
                let ok_bb = self.new_block();
                self.terminate(IrTerminator::BrIf {
                    cond: is_some,
                    then_bb: fail_bb,
                    then_args: Vec::new(),
                    else_bb: ok_bb,
                    else_args: Vec::new(),
                });
                self.switch_to(ok_bb);
            }
            HirPatternKind::Some(inner_pat) => {
                let inner_ty = match val_ty {
                    IrType::Nullable(i) => (**i).clone(),
                    other => other.clone(),
                };
                let is_some_dst = self.fresh_val();
                let is_some = self.emit(IrInst::NullableIsSome {
                    dst: is_some_dst,
                    inner_ty: inner_ty.clone(),
                    val,
                });
                let ok_bb = self.new_block();
                self.terminate(IrTerminator::BrIf {
                    cond: is_some,
                    then_bb: ok_bb,
                    then_args: Vec::new(),
                    else_bb: fail_bb,
                    else_args: Vec::new(),
                });
                self.switch_to(ok_bb);
                let u_dst = self.fresh_val();
                let unwrapped = self.emit(IrInst::NullableUnwrap {
                    dst: u_dst,
                    inner_ty: inner_ty.clone(),
                    val,
                });
                self.lower_pattern(inner_pat, unwrapped, &inner_ty, fail_bb);
            }
            HirPatternKind::Tag { tag, args } => match val_ty {
                IrType::CheckedOverflow(inner) => {
                    let is_ok_dst = self.fresh_val();
                    let is_ok = self.emit(IrInst::CheckedIsOk {
                        dst: is_ok_dst,
                        val,
                    });
                    let ok_bb = self.new_block();
                    if tag == "Ok" {
                        self.terminate(IrTerminator::BrIf {
                            cond: is_ok,
                            then_bb: ok_bb,
                            then_args: Vec::new(),
                            else_bb: fail_bb,
                            else_args: Vec::new(),
                        });
                        self.switch_to(ok_bb);
                        if let Some(arg_pat) = args.first() {
                            let u_dst = self.fresh_val();
                            let unwrapped = self.emit(IrInst::CheckedUnwrap {
                                dst: u_dst,
                                inner_ty: (**inner).clone(),
                                val,
                            });
                            self.lower_pattern(arg_pat, unwrapped, inner, fail_bb);
                        }
                    } else {
                        self.terminate(IrTerminator::BrIf {
                            cond: is_ok,
                            then_bb: fail_bb,
                            then_args: Vec::new(),
                            else_bb: ok_bb,
                            else_args: Vec::new(),
                        });
                        self.switch_to(ok_bb);
                    }
                }
                _ => {
                    let Some((tag_idx, payload_tys)) =
                        self.variant_or_adt_arm_payloads(val_ty, tag)
                    else {
                        self.terminate(IrTerminator::Jump {
                            target: fail_bb,
                            args: Vec::new(),
                        });
                        return;
                    };
                    let tag_dst = self.fresh_val();
                    let tag_v = self.emit(IrInst::VariantTag {
                        dst: tag_dst,
                        ty: val_ty.clone(),
                        val,
                    });
                    let c_dst = self.fresh_val();
                    let c_val = self.emit(IrInst::ConstUint {
                        dst: c_dst,
                        ty: IrType::Int(IntKind::U8),
                        val: tag_idx as u128,
                    });
                    let eq_dst = self.fresh_val();
                    let eq = self.emit(IrInst::Cmp {
                        dst: eq_dst,
                        op: IrCmpOp::Eq,
                        ty: IrType::Int(IntKind::U8),
                        lhs: tag_v,
                        rhs: c_val,
                    });
                    let ok_bb = self.new_block();
                    self.terminate(IrTerminator::BrIf {
                        cond: eq,
                        then_bb: ok_bb,
                        then_args: Vec::new(),
                        else_bb: fail_bb,
                        else_args: Vec::new(),
                    });
                    self.switch_to(ok_bb);
                    for (p_idx, (arg_pat, pty)) in
                        args.iter().zip(payload_tys.iter()).enumerate()
                    {
                        let pv = if pty.has_runtime_repr() {
                            let p_dst = self.fresh_val();
                            self.emit(IrInst::VariantPayload {
                                dst: p_dst,
                                variant_ty: val_ty.clone(),
                                tag_idx,
                                payload_idx: p_idx,
                                payload_ty: pty.clone(),
                                val,
                            })
                        } else {
                            self.emit_unit()
                        };
                        self.lower_pattern(arg_pat, pv, pty, fail_bb);
                    }
                }
            },
            HirPatternKind::NominalWrap(inner_pat) => {
                // Direct ADT pattern match avoids intermediate `UnwrapNominal` allocation and
                // keeps the nominal ADT live as borrowed so FBIP reuses it in-place after match.
                if let IrType::Nominal(nref) = val_ty
                    && matches!(self.type_defs[nref.id.0 as usize].kind, IrTypeDefKind::Adt { .. })
                    && matches!(inner_pat.kind, HirPatternKind::Tag { .. })
                {
                    self.lower_pattern(inner_pat, val, val_ty, fail_bb);
                    return;
                }
                let inner_ty = lower_type(&inner_pat.ty);
                let u_dst = self.fresh_val();
                let unwrapped = self.emit(IrInst::UnwrapNominal {
                    dst: u_dst,
                    from_ty: val_ty.clone(),
                    to_ty: inner_ty.clone(),
                    val,
                });
                self.lower_pattern(inner_pat, unwrapped, &inner_ty, fail_bb);
            }
            HirPatternKind::Record { fields } => {
                let rec_field_tys = self.record_field_tys(val_ty);
                for (opt_idx, _fname, fpat) in fields {
                    let fpat_ty = lower_type(&fpat.ty);
                    if let Some(idx) = opt_idx {
                        let c_fty = rec_field_tys
                            .get(*idx)
                            .cloned()
                            .unwrap_or_else(|| fpat_ty.clone());
                        let mut fv = if c_fty.has_runtime_repr() {
                            let dst = self.fresh_val();
                            self.emit(IrInst::RecordField {
                                dst,
                                val,
                                container_ty: val_ty.clone(),
                                field_idx: *idx,
                                field_ty: c_fty.clone(),
                            })
                        } else {
                            self.emit_unit()
                        };
                        // Optional field matched against a concrete record with non-null `T` field:
                        // lift into `T?` via `MakeSome` before matching the nullable pattern.
                        if matches!(&fpat_ty, IrType::Nullable(_))
                            && !matches!(&c_fty, IrType::Nullable(_))
                        {
                            let ms = self.fresh_val();
                            fv = self.emit(IrInst::MakeSome {
                                dst: ms,
                                inner_ty: c_fty,
                                val: fv,
                            });
                        }
                        self.lower_pattern(fpat, fv, &fpat_ty, fail_bb);
                    } else {
                        // Omitted optional field in monomorphized record: synthesize `null`.
                        let inner_ty = match &fpat_ty {
                            IrType::Nullable(i) => (**i).clone(),
                            other => other.clone(),
                        };
                        let dst = self.fresh_val();
                        let nv = self.emit(IrInst::ConstNull { dst, inner_ty });
                        self.lower_pattern(fpat, nv, &fpat_ty, fail_bb);
                    }
                }
            }
            HirPatternKind::Tuple(elems) => {
                let elem_tys = match val_ty {
                    IrType::Tuple(ts) => ts.clone(),
                    _ => Vec::new(),
                };
                for (i, epat) in elems.iter().enumerate() {
                    let ety = elem_tys
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| lower_type(&epat.ty));
                    let ev = if ety.has_runtime_repr() {
                        let dst = self.fresh_val();
                        self.emit(IrInst::TupleField {
                            dst,
                            val,
                            container_ty: val_ty.clone(),
                            index: i,
                            elem_ty: ety.clone(),
                        })
                    } else {
                        self.emit_unit()
                    };
                    self.lower_pattern(epat, ev, &ety, fail_bb);
                }
            }
            HirPatternKind::Array { elems, rest } => {
                let (elem_ty, total_len) = match val_ty {
                    IrType::Array(e, n) => ((**e).clone(), *n),
                    _ => (IrType::Unit, elems.len()),
                };
                for (i, epat) in elems.iter().enumerate() {
                    let ev = if elem_ty.has_runtime_repr() {
                        let dst = self.fresh_val();
                        self.emit(IrInst::ArrayElem {
                            dst,
                            val,
                            arr_ty: val_ty.clone(),
                            index: i,
                            elem_ty: elem_ty.clone(),
                        })
                    } else {
                        self.emit_unit()
                    };
                    self.lower_pattern(epat, ev, &elem_ty, fail_bb);
                }
                if let Some((rest_id, _, rest_hty)) = rest {
                    let rest_ty = lower_type(rest_hty);
                    let rest_len = total_len.saturating_sub(elems.len());
                    // Boxed or long (> 4 element) tail slices use `ArraySlice`; small unboxed tails
                    // extract elements inline into `MakeArray`.
                    let rest_arr = if rest_ty.is_boxed() || rest_len > 4 {
                        let dst = self.fresh_val();
                        self.emit(IrInst::ArraySlice {
                            dst,
                            val,
                            src_ty: val_ty.clone(),
                            start: elems.len(),
                            dst_ty: rest_ty.clone(),
                        })
                    } else {
                        let mut rest_vals = Vec::with_capacity(rest_len);
                        for i in elems.len()..total_len {
                            let ev = if elem_ty.has_runtime_repr() {
                                let dst = self.fresh_val();
                                self.emit(IrInst::ArrayElem {
                                    dst,
                                    val,
                                    arr_ty: val_ty.clone(),
                                    index: i,
                                    elem_ty: elem_ty.clone(),
                                })
                            } else {
                                self.emit_unit()
                            };
                            rest_vals.push(ev);
                        }
                        let dst = self.fresh_val();
                        self.emit(IrInst::MakeArray {
                            dst,
                            ty: rest_ty.clone(),
                            elem_ty,
                            elems: rest_vals,
                        })
                    };
                    self.local_tys.insert(*rest_id, rest_ty);
                    self.env.insert(*rest_id, rest_arr);
                }
            }
            HirPatternKind::Or(alts) => {
                if alts.is_empty() {
                    self.terminate(IrTerminator::Jump {
                        target: fail_bb,
                        args: Vec::new(),
                    });
                    return;
                }
                // All alternatives in an `Or` pattern are type-checked to bind the same locals
                // and types, so collecting from `alts[0]` defines `or_ok_bb`'s parameter signature.
                let mut bound = Vec::new();
                collect_pattern_bindings(&alts[0], &mut bound);
                let or_ok_bb = self.new_block();
                let mut ok_params = Vec::with_capacity(bound.len());
                for (_, bty) in &bound {
                    ok_params.push(self.add_block_param(or_ok_bb, bty.clone()));
                }

                let env_start = self.env.clone();
                for (i, alt) in alts.iter().enumerate() {
                    let is_last = i + 1 == alts.len();
                    let alt_fail = if is_last { fail_bb } else { self.new_block() };
                    self.env = env_start.clone();
                    self.lower_pattern(alt, val, val_ty, alt_fail);
                    if !self.terminated {
                        let args: Vec<ValueId> =
                            bound.iter().map(|(bid, _)| self.env[bid]).collect();
                        self.terminate(IrTerminator::Jump {
                            target: or_ok_bb,
                            args,
                        });
                    }
                    if !is_last {
                        self.switch_to(alt_fail);
                    }
                }

                self.switch_to(or_ok_bb);
                self.env = env_start;
                for ((bid, bty), pv) in bound.into_iter().zip(ok_params) {
                    self.local_tys.insert(bid, bty);
                    self.env.insert(bid, pv);
                }
            }
        }
    }

    /// Emits an equality check `val == lit` for literal pattern matching, branching to `fail_bb`
    /// on mismatch and leaving the builder positioned at the newly created match-success block.
    fn emit_pat_eq_check(&mut self, val: ValueId, lit: ValueId, ty: &IrType, fail_bb: BlockId) {
        let eq_dst = self.fresh_val();
        let eq = self.emit(IrInst::Cmp {
            dst: eq_dst,
            op: IrCmpOp::Eq,
            ty: ty.clone(),
            lhs: val,
            rhs: lit,
        });
        let ok_bb = self.new_block();
        self.terminate(IrTerminator::BrIf {
            cond: eq,
            then_bb: ok_bb,
            then_args: Vec::new(),
            else_bb: fail_bb,
            else_args: Vec::new(),
        });
        self.switch_to(ok_bb);
    }

    /// Lowers a specialized two-arm `match` over a `Nullable` scrutinee (`null` vs `some`).
    fn lower_match_nullable(
        &mut self,
        scrutinee: &HirExpr,
        null_body: &HirExpr,
        some_binding: Option<&(LocalId, String, HirType)>,
        some_body: &HirExpr,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let scrut_ty = lower_type(&scrutinee.ty);
        let inner_ty = match scrut_ty {
            IrType::Nullable(i) => *i,
            other => other,
        };
        let scrut_v = self.lower_expr(scrutinee)?;
        let is_some_dst = self.fresh_val();
        let is_some = self.emit(IrInst::NullableIsSome {
            dst: is_some_dst,
            inner_ty: inner_ty.clone(),
            val: scrut_v,
        });

        let env_before = self.env.clone();
        let some_bb = self.new_block();
        let null_bb = self.new_block();
        self.terminate(IrTerminator::BrIf {
            cond: is_some,
            then_bb: some_bb,
            then_args: Vec::new(),
            else_bb: null_bb,
            else_args: Vec::new(),
        });

        self.switch_to(some_bb);
        self.env = env_before.clone();
        if let Some((id, _, _)) = some_binding {
            let u_dst = self.fresh_val();
            let u_val = self.emit(IrInst::NullableUnwrap {
                dst: u_dst,
                inner_ty: inner_ty.clone(),
                val: scrut_v,
            });
            self.local_tys.insert(*id, inner_ty);
            self.env.insert(*id, u_val);
        }
        let some_val = self.lower_expr(some_body);
        let some_exit = (!self.terminated).then_some((self.cur_bb, some_val, self.env.clone()));

        self.switch_to(null_bb);
        self.env = env_before.clone();
        let null_val = self.lower_expr(null_body);
        let null_exit = (!self.terminated).then_some((self.cur_bb, null_val, self.env.clone()));

        self.merge_two_branches(env_before, some_exit, null_exit, result_ty)
    }

    /// Lowers short-circuiting boolean `and` (`is_and = true`) or `or` (`is_and = false`)
    /// using explicit CFG branching so `rhs` is only evaluated when needed.
    ///
    /// Threads any outer locals mutated inside `rhs` through `merge_bb` block parameters.
    fn lower_short_circuit(&mut self, lhs_val: ValueId, rhs: &HirExpr, is_and: bool) -> Option<ValueId> {
        let env_before = self.env.clone();
        let rhs_bb = self.new_block();
        let short_bb = self.new_block();
        let merge_bb = self.new_block();

        if is_and {
            self.terminate(IrTerminator::BrIf {
                cond: lhs_val,
                then_bb: rhs_bb,
                then_args: Vec::new(),
                else_bb: short_bb,
                else_args: Vec::new(),
            });
        } else {
            self.terminate(IrTerminator::BrIf {
                cond: lhs_val,
                then_bb: short_bb,
                then_args: Vec::new(),
                else_bb: rhs_bb,
                else_args: Vec::new(),
            });
        }

        self.switch_to(rhs_bb);
        self.env = env_before.clone();
        let rhs_val = self.lower_expr(rhs);
        let rhs_end_bb = (!self.terminated).then_some(self.cur_bb);
        let rhs_env = self.env.clone();

        self.switch_to(short_bb);
        self.env = env_before.clone();
        let dst_const = self.fresh_val();
        let short_val = self.emit(IrInst::ConstBool {
            dst: dst_const,
            val: !is_and,
        });
        let short_end_bb = self.cur_bb;

        let mutated = diff_mutated_locals(&env_before, &rhs_env, &env_before);
        let res_param = self.add_block_param(merge_bb, IrType::Bool);
        let mut merge_mut_params = Vec::with_capacity(mutated.len());
        for &id in &mutated {
            let ty = self.local_tys[&id].clone();
            merge_mut_params.push(self.add_block_param(merge_bb, ty));
        }

        if let Some(bb_idx) = rhs_end_bb {
            let mut args = vec![rhs_val.unwrap()];
            for id in &mutated {
                args.push(rhs_env[id]);
            }
            self.blocks[bb_idx].terminator = IrTerminator::Jump {
                target: merge_bb,
                args,
            };
        }

        {
            let mut args = vec![short_val];
            for id in &mutated {
                args.push(env_before[id]);
            }
            self.blocks[short_end_bb].terminator = IrTerminator::Jump {
                target: merge_bb,
                args,
            };
        }

        self.switch_to(merge_bb);
        self.env = env_before;
        for (id, pv) in mutated.into_iter().zip(merge_mut_params) {
            self.env.insert(id, pv);
        }
        Some(res_param)
    }

    /// Lowers an `if` / `else` expression, merging live branch results and mutated outer locals
    /// via [`Self::merge_two_branches`].
    fn lower_if(
        &mut self,
        cond: &HirExpr,
        then_block: &HirBlock,
        else_branch: Option<&HirExpr>,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let cond_val = self.lower_expr(cond)?;
        let env_before = self.env.clone();
        let then_bb = self.new_block();
        let else_bb = self.new_block();

        self.terminate(IrTerminator::BrIf {
            cond: cond_val,
            then_bb,
            then_args: Vec::new(),
            else_bb,
            else_args: Vec::new(),
        });

        self.switch_to(then_bb);
        self.env = env_before.clone();
        let then_val = self.lower_block(then_block);
        let then_exit = (!self.terminated).then_some((self.cur_bb, then_val, self.env.clone()));

        self.switch_to(else_bb);
        self.env = env_before.clone();
        let else_val = match else_branch {
            Some(el) => self.lower_expr(el),
            None => Some(self.emit_unit()),
        };
        let else_exit = (!self.terminated).then_some((self.cur_bb, else_val, self.env.clone()));

        self.merge_two_branches(env_before, then_exit, else_exit, result_ty)
    }

    /// Lowers a specialized two-arm `match` on a `CheckedOverflow(T)` scrutinee (`Ok` vs `Overflow`).
    fn lower_match_checked(
        &mut self,
        scrutinee: &HirExpr,
        ok_binding: Option<&(LocalId, String, HirType)>,
        ok_body: &HirExpr,
        overflow_body: &HirExpr,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let scrut_val = self.lower_expr(scrutinee)?;
        let dst_ok = self.fresh_val();
        let is_ok = self.emit(IrInst::CheckedIsOk {
            dst: dst_ok,
            val: scrut_val,
        });

        let env_before = self.env.clone();
        let ok_bb = self.new_block();
        let overflow_bb = self.new_block();

        self.terminate(IrTerminator::BrIf {
            cond: is_ok,
            then_bb: ok_bb,
            then_args: Vec::new(),
            else_bb: overflow_bb,
            else_args: Vec::new(),
        });

        self.switch_to(ok_bb);
        self.env = env_before.clone();
        if let Some((id, _, inner_ty)) = ok_binding {
            let ir_inner = lower_type(inner_ty);
            let dst_payload = self.fresh_val();
            let payload = self.emit(IrInst::CheckedUnwrap {
                dst: dst_payload,
                inner_ty: ir_inner.clone(),
                val: scrut_val,
            });
            self.local_tys.insert(*id, ir_inner);
            self.env.insert(*id, payload);
        }
        let ok_val = self.lower_expr(ok_body);
        let ok_exit = (!self.terminated).then_some((self.cur_bb, ok_val, self.env.clone()));

        self.switch_to(overflow_bb);
        self.env = env_before.clone();
        let ov_val = self.lower_expr(overflow_body);
        let ov_exit = (!self.terminated).then_some((self.cur_bb, ov_val, self.env.clone()));

        self.merge_two_branches(env_before, ok_exit, ov_exit, result_ty)
    }

    /// Lowers a flat `match` over scalar literals as sequential equality branches followed by
    /// an optional default arm.
    fn lower_match_scalar(
        &mut self,
        scrutinee: &HirExpr,
        arms: &[HirScalarArm],
        default_arm: Option<&(Option<(LocalId, String)>, Box<HirExpr>)>,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let scrut_ty = lower_type(&scrutinee.ty);
        let scrut_val = self.lower_expr(scrutinee)?;
        let env_before = self.env.clone();
        let mut exits: Vec<(usize, Option<ValueId>, HashMap<LocalId, ValueId>)> = Vec::new();

        for arm in arms {
            let lit_val = self.lower_expr(&arm.literal)?;
            let cmp_dst = self.fresh_val();
            let eq = self.emit(IrInst::Cmp {
                dst: cmp_dst,
                op: IrCmpOp::Eq,
                ty: scrut_ty.clone(),
                lhs: scrut_val,
                rhs: lit_val,
            });

            let arm_bb = self.new_block();
            let next_bb = self.new_block();
            self.terminate(IrTerminator::BrIf {
                cond: eq,
                then_bb: arm_bb,
                then_args: Vec::new(),
                else_bb: next_bb,
                else_args: Vec::new(),
            });

            self.switch_to(arm_bb);
            self.env = env_before.clone();
            let body_val = self.lower_expr(&arm.body);
            if !self.terminated {
                exits.push((self.cur_bb, body_val, self.env.clone()));
            }

            self.switch_to(next_bb);
            self.env = env_before.clone();
        }

        if let Some((bind, body)) = default_arm {
            if let Some((id, _)) = bind {
                self.local_tys.insert(*id, scrut_ty.clone());
                self.env.insert(*id, scrut_val);
            }
            let body_val = self.lower_expr(body);
            if !self.terminated {
                exits.push((self.cur_bb, body_val, self.env.clone()));
            }
        } else {
            self.terminate(IrTerminator::Unreachable);
        }

        self.merge_multi_branches(env_before, exits, result_ty)
    }

    /// Joins zero or more live branch exits into a fresh `merge_bb` with typed block parameters
    /// for the expression result (if runtime-represented) and every outer local mutated by any exit.
    ///
    /// Returns `None` and marks the builder terminated when all branches diverged.
    fn merge_multi_branches(
        &mut self,
        env_before: HashMap<LocalId, ValueId>,
        exits: Vec<(usize, Option<ValueId>, HashMap<LocalId, ValueId>)>,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        if exits.is_empty() {
            self.terminated = true;
            return None;
        }
        let merge_bb = self.new_block();
        let mut mutated_set = BTreeSet::new();
        for (_, _, env_exit) in &exits {
            for (id, prev_v) in &env_before {
                if env_exit.get(id) != Some(prev_v) {
                    mutated_set.insert(*id);
                }
            }
        }
        let mutated: Vec<LocalId> = mutated_set.into_iter().collect();

        let res_param = if result_ty.has_runtime_repr() {
            Some(self.add_block_param(merge_bb, result_ty.clone()))
        } else {
            None
        };
        let mut merge_mut_params = Vec::with_capacity(mutated.len());
        for &id in &mutated {
            let ty = self.local_tys[&id].clone();
            merge_mut_params.push(self.add_block_param(merge_bb, ty));
        }

        for (bb_idx, val_opt, env_exit) in exits {
            let mut args = Vec::new();
            if res_param.is_some() {
                args.push(val_opt.unwrap());
            }
            for id in &mutated {
                args.push(env_exit[id]);
            }
            self.blocks[bb_idx].terminator = IrTerminator::Jump {
                target: merge_bb,
                args,
            };
        }

        self.switch_to(merge_bb);
        self.env = env_before;
        for (id, pv) in mutated.into_iter().zip(merge_mut_params) {
            self.env.insert(id, pv);
        }
        if let Some(rv) = res_param {
            Some(rv)
        } else {
            Some(self.emit_unit())
        }
    }

    /// Joins two optional live branch exits (`a`, `b`), avoiding a merge block when only one
    /// branch continues and returning `None` if both diverged.
    ///
    /// When both branches survive, allocates block parameters for the result (if runtime-sized)
    /// and any local in `env_before` modified on either branch.
    fn merge_two_branches(
        &mut self,
        env_before: HashMap<LocalId, ValueId>,
        a: Option<(usize, Option<ValueId>, HashMap<LocalId, ValueId>)>,
        b: Option<(usize, Option<ValueId>, HashMap<LocalId, ValueId>)>,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        match (a, b) {
            (None, None) => {
                self.terminated = true;
                None
            }
            (Some((bb_idx, val_opt, env_exit)), None)
            | (None, Some((bb_idx, val_opt, env_exit))) => {
                // Single surviving branch: continue emitting directly into it without a merge block,
                // dropping any branch-local bindings absent from `env_before`.
                self.cur_bb = bb_idx;
                self.terminated = false;
                self.env = env_before;
                for (id, v) in env_exit {
                    if self.env.contains_key(&id) {
                        self.env.insert(id, v);
                    }
                }
                if result_ty.has_runtime_repr() {
                    val_opt
                } else {
                    Some(self.emit_unit())
                }
            }
            (Some((bb_a, val_a, env_a)), Some((bb_b, val_b, env_b))) => {
                let merge_bb = self.new_block();
                let mutated = diff_mutated_locals(&env_before, &env_a, &env_b);

                let res_param = if result_ty.has_runtime_repr() {
                    Some(self.add_block_param(merge_bb, result_ty.clone()))
                } else {
                    None
                };
                let mut merge_mut_params = Vec::with_capacity(mutated.len());
                for &id in &mutated {
                    let ty = self.local_tys[&id].clone();
                    merge_mut_params.push(self.add_block_param(merge_bb, ty));
                }

                let mut args_a = Vec::new();
                if res_param.is_some() {
                    args_a.push(val_a.unwrap());
                }
                for id in &mutated {
                    args_a.push(env_a[id]);
                }
                self.blocks[bb_a].terminator = IrTerminator::Jump {
                    target: merge_bb,
                    args: args_a,
                };

                let mut args_b = Vec::new();
                if res_param.is_some() {
                    args_b.push(val_b.unwrap());
                }
                for id in &mutated {
                    args_b.push(env_b[id]);
                }
                self.blocks[bb_b].terminator = IrTerminator::Jump {
                    target: merge_bb,
                    args: args_b,
                };

                self.switch_to(merge_bb);
                self.env = env_before;
                for (id, pv) in mutated.into_iter().zip(merge_mut_params) {
                    self.env.insert(id, pv);
                }
                if let Some(rv) = res_param {
                    Some(rv)
                } else {
                    Some(self.emit_unit())
                }
            }
        }
    }

    /// Emits the constant integer `1` typed as `ty` (falling back to `usize` for non-int types).
    fn emit_int_one(&mut self, ty: &IrType) -> ValueId {
        let dst = self.fresh_val();
        match ty {
            IrType::Int(k) if k.is_signed() => self.emit(IrInst::ConstInt {
                dst,
                ty: ty.clone(),
                val: 1,
            }),
            IrType::Int(_) => self.emit(IrInst::ConstUint {
                dst,
                ty: ty.clone(),
                val: 1,
            }),
            _ => self.emit(IrInst::ConstUint {
                dst,
                ty: IrType::Int(IntKind::Usize),
                val: 1,
            }),
        }
    }

    /// Lowers `.map(f)` on `[T; N]`, `Array[T]`, or bounded `Range[T]` into SSA loops
    /// invoking `f` via `CallIndirect`.
    ///
    /// For fixed-size arrays with `N >= 1`, seeds the output buffer with `MakeArrayRepeat(f(arr[0]), N)`
    /// so no default value of `U` is required, then overwrites indices `1..N`.
    fn lower_collection_map(
        &mut self,
        receiver: &HirExpr,
        func: &HirExpr,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let recv_ty = lower_type(&receiver.ty);
        let func_ty = lower_type(&func.ty);
        let recv_v = self.lower_expr(receiver)?;
        let func_v = self.lower_expr(func)?;
        let out_elem_ty = match result_ty {
            IrType::Array(e, _) | IrType::DynArray(e) => (**e).clone(),
            _ => IrType::Unit,
        };

        // Runtime-sized `Array[T].map(f) -> Array[U]` (seeds with element 0, FBIP writes 1..len).
        if let IrType::DynArray(elem_ty) = &recv_ty {
            let idx_ty = IrType::Int(IntKind::Usize);
            let len_d = self.fresh_val();
            let len_v = self.emit(IrInst::ReadMethod {
                dst: len_d,
                op: ReadMethodOp::DynArrayLen,
                receiver: recv_v,
                recv_ty: recv_ty.clone(),
                args: Vec::new(),
                arg_tys: Vec::new(),
                ret_ty: idx_ty.clone(),
            });
            let zero = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstUint {
                    dst: d,
                    ty: idx_ty.clone(),
                    val: 0,
                })
            };
            let one = self.emit_int_one(&idx_ty);
            let is_empty_d = self.fresh_val();
            let is_empty = self.emit(IrInst::Cmp {
                dst: is_empty_d,
                op: IrCmpOp::Eq,
                ty: idx_ty.clone(),
                lhs: len_v,
                rhs: zero,
            });

            let empty_bb = self.new_block();
            let nonempty_bb = self.new_block();
            let hdr_bb = self.new_block();
            let body_bb = self.new_block();
            let exit_bb = self.new_block();
            let exit_out = self.add_block_param(exit_bb, result_ty.clone());

            self.terminate(IrTerminator::BrIf {
                cond: is_empty,
                then_bb: empty_bb,
                then_args: Vec::new(),
                else_bb: nonempty_bb,
                else_args: Vec::new(),
            });

            self.switch_to(empty_bb);
            let emp_d = self.fresh_val();
            let emp = self.emit(IrInst::CtorCall {
                dst: emp_d,
                op: CtorOp::DynArrayEmpty,
                args: Vec::new(),
                arg_tys: Vec::new(),
                ret_ty: result_ty.clone(),
            });
            self.terminate(IrTerminator::Jump {
                target: exit_bb,
                args: vec![emp],
            });

            self.switch_to(nonempty_bb);
            let e0_d = self.fresh_val();
            let e0 = self.emit(IrInst::IndexRead {
                dst: e0_d,
                receiver: recv_v,
                recv_ty: recv_ty.clone(),
                index: zero,
                idx_ty: idx_ty.clone(),
                elem_ty: (**elem_ty).clone(),
            });
            let m0_d = self.fresh_val();
            let m0 = self.emit(IrInst::CallIndirect {
                slot: None,
                mut_out: None,
                dst: m0_d,
                callee: func_v,
                callee_ty: func_ty.clone(),
                args: vec![e0],
                arg_tys: vec![(**elem_ty).clone()],
                ret_ty: out_elem_ty.clone(),
            });
            let seed_d = self.fresh_val();
            let seed_out = self.emit(IrInst::CtorCall {
                dst: seed_d,
                op: CtorOp::DynArrayNew,
                args: vec![len_v, m0],
                arg_tys: vec![idx_ty.clone(), out_elem_ty.clone()],
                ret_ty: result_ty.clone(),
            });
            let i_p = self.add_block_param(hdr_bb, idx_ty.clone());
            let out_p = self.add_block_param(hdr_bb, result_ty.clone());
            self.terminate(IrTerminator::Jump {
                target: hdr_bb,
                args: vec![one, seed_out],
            });

            self.switch_to(hdr_bb);
            let cond_d = self.fresh_val();
            let cond = self.emit(IrInst::Cmp {
                dst: cond_d,
                op: IrCmpOp::Lt,
                ty: idx_ty.clone(),
                lhs: i_p,
                rhs: len_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond,
                then_bb: body_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: vec![out_p],
            });

            self.switch_to(body_bb);
            let el_d = self.fresh_val();
            let el = self.emit(IrInst::IndexRead {
                dst: el_d,
                receiver: recv_v,
                recv_ty: recv_ty.clone(),
                index: i_p,
                idx_ty: idx_ty.clone(),
                elem_ty: (**elem_ty).clone(),
            });
            let mv_d = self.fresh_val();
            let mv = self.emit(IrInst::CallIndirect {
                slot: None,
                mut_out: None,
                dst: mv_d,
                callee: func_v,
                callee_ty: func_ty,
                args: vec![el],
                arg_tys: vec![(**elem_ty).clone()],
                ret_ty: out_elem_ty.clone(),
            });
            let next_out = self.fresh_val();
            self.emit_raw(IrInst::IndexWrite {
                new_recv: next_out,
                receiver: out_p,
                recv_ty: result_ty.clone(),
                index: i_p,
                idx_ty: idx_ty.clone(),
                val: mv,
                val_ty: out_elem_ty,
            });
            let next_i_d = self.fresh_val();
            let next_i = self.emit(IrInst::Binary {
                dst: next_i_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty,
                lhs: i_p,
                rhs: one,
            });
            self.terminate(IrTerminator::Jump {
                target: hdr_bb,
                args: vec![next_i, next_out],
            });

            self.switch_to(exit_bb);
            return Some(exit_out);
        }

        // Fixed-size array `[T; N].map(f) -> [U; N]`
        if let IrType::Array(elem_ty, n) = &recv_ty {
            let n = *n;
            if n == 0 {
                let dst = self.fresh_val();
                return Some(self.emit(IrInst::MakeArray {
                    dst,
                    ty: result_ty.clone(),
                    elem_ty: out_elem_ty,
                    elems: Vec::new(),
                }));
            }
            // Compute element 0 upfront to seed the result array without requiring a `Default` value.
            let e0 = if elem_ty.has_runtime_repr() {
                let d = self.fresh_val();
                self.emit(IrInst::ArrayElem {
                    dst: d,
                    val: recv_v,
                    arr_ty: recv_ty.clone(),
                    index: 0,
                    elem_ty: (**elem_ty).clone(),
                })
            } else {
                self.emit_unit()
            };
            let m0_dst = self.fresh_val();
            let m0 = self.emit(IrInst::CallIndirect {
                slot: None,
                mut_out: None,
                dst: m0_dst,
                callee: func_v,
                callee_ty: func_ty.clone(),
                args: vec![e0],
                arg_tys: vec![(**elem_ty).clone()],
                ret_ty: out_elem_ty.clone(),
            });
            if n == 1 {
                let dst = self.fresh_val();
                return Some(self.emit(IrInst::MakeArray {
                    dst,
                    ty: result_ty.clone(),
                    elem_ty: out_elem_ty,
                    elems: vec![m0],
                }));
            }
            let init_dst = self.fresh_val();
            let init_out = self.emit(IrInst::MakeArrayRepeat {
                dst: init_dst,
                ty: result_ty.clone(),
                elem_ty: out_elem_ty.clone(),
                elem: m0,
                count: n,
            });
            let idx_ty = IrType::Int(IntKind::Usize);
            let start_i = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstUint {
                    dst: d,
                    ty: idx_ty.clone(),
                    val: 1,
                })
            };
            let end_n = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstUint {
                    dst: d,
                    ty: idx_ty.clone(),
                    val: n as u128,
                })
            };
            let one = self.emit_int_one(&idx_ty);

            let hdr_bb = self.new_block();
            let body_bb = self.new_block();
            let exit_bb = self.new_block();
            let i_p = self.add_block_param(hdr_bb, idx_ty.clone());
            let out_p = self.add_block_param(hdr_bb, result_ty.clone());

            self.terminate(IrTerminator::Jump {
                target: hdr_bb,
                args: vec![start_i, init_out],
            });

            self.switch_to(hdr_bb);
            let cond_d = self.fresh_val();
            let cond = self.emit(IrInst::Cmp {
                dst: cond_d,
                op: IrCmpOp::Lt,
                ty: idx_ty.clone(),
                lhs: i_p,
                rhs: end_n,
            });
            self.terminate(IrTerminator::BrIf {
                cond,
                then_bb: body_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: Vec::new(),
            });

            self.switch_to(body_bb);
            let elem_d = self.fresh_val();
            let elem = self.emit(IrInst::IndexRead {
                dst: elem_d,
                receiver: recv_v,
                recv_ty: recv_ty.clone(),
                index: i_p,
                idx_ty: idx_ty.clone(),
                elem_ty: (**elem_ty).clone(),
            });
            let mapped_d = self.fresh_val();
            let mapped = self.emit(IrInst::CallIndirect {
                slot: None,
                mut_out: None,
                dst: mapped_d,
                callee: func_v,
                callee_ty: func_ty,
                args: vec![elem],
                arg_tys: vec![(**elem_ty).clone()],
                ret_ty: out_elem_ty.clone(),
            });
            let next_out = self.fresh_val();
            self.emit_raw(IrInst::IndexWrite {
                new_recv: next_out,
                receiver: out_p,
                recv_ty: result_ty.clone(),
                index: i_p,
                idx_ty: idx_ty.clone(),
                val: mapped,
                val_ty: out_elem_ty,
            });
            let next_i_d = self.fresh_val();
            let next_i = self.emit(IrInst::Binary {
                dst: next_i_d,
                op: IrBinOp::Add,
                ty: idx_ty,
                lhs: i_p,
                rhs: one,
                checked: false,
            });
            self.terminate(IrTerminator::Jump {
                target: hdr_bb,
                args: vec![next_i, next_out],
            });

            self.switch_to(exit_bb);
            return Some(out_p);
        }

        // Bounded Range `(a..b).map(f)` / `(a..=b).map(f) -> Array[U]`
        if let IrType::Range(kind @ (RangeKind::HalfOpen | RangeKind::Inclusive), Some(elem_ty)) =
            &recv_ty
        {
            let elem_ty = (**elem_ty).clone();
            let inclusive = *kind == RangeKind::Inclusive;
            let idx_ty = IrType::Int(IntKind::Usize);
            let start_d = self.fresh_val();
            let start_v = self.emit(IrInst::RangeStart {
                dst: start_d,
                range: recv_v,
                kind: *kind,
                elem_ty: elem_ty.clone(),
            });
            let end_d = self.fresh_val();
            let end_v = self.emit(IrInst::RangeEnd {
                dst: end_d,
                range: recv_v,
                kind: *kind,
                elem_ty: elem_ty.clone(),
            });

            let empty_bb = self.new_block();
            let non_empty_bb = self.new_block();
            let body_bb = self.new_block();
            let step_bb = self.new_block();
            let exit_bb = self.new_block();
            let exit_out = self.add_block_param(exit_bb, result_ty.clone());

            let enter_d = self.fresh_val();
            let enter = self.emit(IrInst::Cmp {
                dst: enter_d,
                op: if inclusive { IrCmpOp::Le } else { IrCmpOp::Lt },
                ty: elem_ty.clone(),
                lhs: start_v,
                rhs: end_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond: enter,
                then_bb: non_empty_bb,
                then_args: Vec::new(),
                else_bb: empty_bb,
                else_args: Vec::new(),
            });

            self.switch_to(empty_bb);
            let empty_d = self.fresh_val();
            let empty_arr = self.emit(IrInst::CtorCall {
                dst: empty_d,
                op: CtorOp::DynArrayEmpty,
                args: Vec::new(),
                arg_tys: Vec::new(),
                ret_ty: result_ty.clone(),
            });
            self.terminate(IrTerminator::Jump {
                target: exit_bb,
                args: vec![empty_arr],
            });

            self.switch_to(non_empty_bb);
            let len_v = self.emit_range_len_usize(start_v, end_v, &elem_ty, inclusive);
            let elem_one = self.emit_int_one(&elem_ty);
            let idx_one = self.emit_int_one(&idx_ty);

            let first_d = self.fresh_val();
            let first_mapped = self.emit(IrInst::CallIndirect {
                slot: None,
                mut_out: None,
                dst: first_d,
                callee: func_v,
                callee_ty: func_ty.clone(),
                args: vec![start_v],
                arg_tys: vec![elem_ty.clone()],
                ret_ty: out_elem_ty.clone(),
            });
            let init_d = self.fresh_val();
            let init_out = self.emit(IrInst::CtorCall {
                dst: init_d,
                op: CtorOp::DynArrayNew,
                args: vec![len_v, first_mapped],
                arg_tys: vec![idx_ty.clone(), out_elem_ty.clone()],
                ret_ty: result_ty.clone(),
            });

            let has_more_d = self.fresh_val();
            let has_more = self.emit(IrInst::Cmp {
                dst: has_more_d,
                op: IrCmpOp::Lt,
                ty: idx_ty.clone(),
                lhs: idx_one,
                rhs: len_v,
            });
            let start_next_bb = self.new_block();
            self.terminate(IrTerminator::BrIf {
                cond: has_more,
                then_bb: start_next_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: vec![init_out],
            });

            self.switch_to(start_next_bb);
            let cur1_d = self.fresh_val();
            let cur1 = self.emit(IrInst::Binary {
                dst: cur1_d,
                op: IrBinOp::Add,
                ty: elem_ty.clone(),
                lhs: start_v,
                rhs: elem_one,
                checked: false,
            });
            let i_p = self.add_block_param(body_bb, idx_ty.clone());
            let cur_p = self.add_block_param(body_bb, elem_ty.clone());
            let out_p = self.add_block_param(body_bb, result_ty.clone());
            self.terminate(IrTerminator::Jump {
                target: body_bb,
                args: vec![idx_one, cur1, init_out],
            });

            self.switch_to(body_bb);
            let mapped_d = self.fresh_val();
            let mapped = self.emit(IrInst::CallIndirect {
                slot: None,
                mut_out: None,
                dst: mapped_d,
                callee: func_v,
                callee_ty: func_ty,
                args: vec![cur_p],
                arg_tys: vec![elem_ty.clone()],
                ret_ty: out_elem_ty.clone(),
            });
            let next_out = self.fresh_val();
            self.emit_raw(IrInst::IndexWrite {
                new_recv: next_out,
                receiver: out_p,
                recv_ty: result_ty.clone(),
                index: i_p,
                idx_ty: idx_ty.clone(),
                val: mapped,
                val_ty: out_elem_ty,
            });
            let next_i_d = self.fresh_val();
            let next_i = self.emit(IrInst::Binary {
                dst: next_i_d,
                op: IrBinOp::Add,
                ty: idx_ty.clone(),
                lhs: i_p,
                rhs: idx_one,
                checked: false,
            });
            // Check `next_i < len_v` before incrementing `cur_p` so `end_v == T::MAX` never overflows.
            let cont_d = self.fresh_val();
            let cont = self.emit(IrInst::Cmp {
                dst: cont_d,
                op: IrCmpOp::Lt,
                ty: idx_ty,
                lhs: next_i,
                rhs: len_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond: cont,
                then_bb: step_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: vec![next_out],
            });

            self.switch_to(step_bb);
            let next_cur_d = self.fresh_val();
            let next_cur = self.emit(IrInst::Binary {
                dst: next_cur_d,
                op: IrBinOp::Add,
                ty: elem_ty,
                lhs: cur_p,
                rhs: elem_one,
                checked: false,
            });
            self.terminate(IrTerminator::Jump {
                target: body_bb,
                args: vec![next_i, next_cur, next_out],
            });

            self.switch_to(exit_bb);
            return Some(exit_out);
        }

        Some(self.emit_unit())
    }

    /// Computes exact element count `usize` for a proven non-empty bounded integer range.
    fn emit_range_len_usize(
        &mut self,
        start_v: ValueId,
        end_v: ValueId,
        elem_ty: &IrType,
        inclusive: bool,
    ) -> ValueId {
        let idx_ty = IrType::Int(IntKind::Usize);
        let diff_d = self.fresh_val();
        let diff = self.emit(IrInst::Binary {
            dst: diff_d,
            op: IrBinOp::Sub,
            ty: elem_ty.clone(),
            lhs: end_v,
            rhs: start_v,
            checked: false,
        });
        let diff_usize = match elem_ty {
            IrType::Int(IntKind::Usize) => diff,
            IrType::Int(
                IntKind::I64 | IntKind::U64 | IntKind::Isize | IntKind::I128 | IntKind::U128,
            ) => {
                let d = self.fresh_val();
                self.emit(IrInst::TruncCast {
                    dst: d,
                    val: diff,
                    from_ty: elem_ty.clone(),
                    to_ty: idx_ty.clone(),
                })
            }
            IrType::Int(k) => {
                let u_kind = match k {
                    IntKind::I8 | IntKind::U8 => IntKind::U8,
                    IntKind::I16 | IntKind::U16 => IntKind::U16,
                    IntKind::I32 | IntKind::U32 => IntKind::U32,
                    _ => IntKind::Usize,
                };
                let as_u = if *k == u_kind {
                    diff
                } else {
                    let d = self.fresh_val();
                    self.emit(IrInst::TruncCast {
                        dst: d,
                        val: diff,
                        from_ty: elem_ty.clone(),
                        to_ty: IrType::Int(u_kind),
                    })
                };
                let d = self.fresh_val();
                self.emit(IrInst::Widen {
                    dst: d,
                    val: as_u,
                    from_ty: IrType::Int(u_kind),
                    to_ty: idx_ty.clone(),
                })
            }
            _ => diff,
        };
        if inclusive {
            let one = self.emit_int_one(&idx_ty);
            let d = self.fresh_val();
            self.emit(IrInst::Binary {
                dst: d,
                op: IrBinOp::Add,
                ty: idx_ty,
                lhs: diff_usize,
                rhs: one,
                checked: false,
            })
        } else {
            diff_usize
        }
    }

    /// Lowers `.filter(pred)` on `[T; N]`, `Array[T]`, or bounded `Range[T]` -> `Array[T]`.
    ///
    /// Evaluates `pred` once per element into a `Bool` mask and packs kept elements into an
    /// exact-length `Array[T]` (overflow-safe at `T::MAX` for inclusive ranges).
    fn lower_collection_filter(
        &mut self,
        receiver: &HirExpr,
        func: &HirExpr,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let recv_ty = lower_type(&receiver.ty);
        let func_ty = lower_type(&func.ty);
        let recv_v = self.lower_expr(receiver)?;
        let func_v = self.lower_expr(func)?;
        let elem_ty = match result_ty {
            IrType::DynArray(e) => (**e).clone(),
            _ => IrType::Unit,
        };

        // `Array[T].filter(f) -> Array[T]` and `[T; N].filter(f) -> Array[T]`:
        // evaluates `f` once per element into a Bool mask, then packs kept elements
        // into an exact-length `Array[T]` (zero `Vec` dependency).
        if matches!(
            (&recv_ty, result_ty),
            (IrType::DynArray(_) | IrType::Array(_, _), IrType::DynArray(_))
        ) {
            let idx_ty = IrType::Int(IntKind::Usize);
            let mask_ty = IrType::DynArray(Box::new(IrType::Bool));
            let len_v = match &recv_ty {
                IrType::Array(_, n) => {
                    let len_d = self.fresh_val();
                    self.emit(IrInst::ConstUint {
                        dst: len_d,
                        ty: idx_ty.clone(),
                        val: *n as u128,
                    })
                }
                IrType::DynArray(_) => {
                    let len_d = self.fresh_val();
                    self.emit(IrInst::ReadMethod {
                        dst: len_d,
                        op: ReadMethodOp::DynArrayLen,
                        receiver: recv_v,
                        recv_ty: recv_ty.clone(),
                        args: Vec::new(),
                        arg_tys: Vec::new(),
                        ret_ty: idx_ty.clone(),
                    })
                }
                _ => unreachable!(),
            };
            let zero = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstUint {
                    dst: d,
                    ty: idx_ty.clone(),
                    val: 0,
                })
            };
            let one = self.emit_int_one(&idx_ty);
            let false_v = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstBool { dst: d, val: false })
            };
            let true_v = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstBool { dst: d, val: true })
            };
            let mask_init_d = self.fresh_val();
            let mask_init = self.emit(IrInst::CtorCall {
                dst: mask_init_d,
                op: CtorOp::DynArrayNew,
                args: vec![len_v, false_v],
                arg_tys: vec![idx_ty.clone(), IrType::Bool],
                ret_ty: mask_ty.clone(),
            });

            // Pass 1: evaluate `f(arr[i])` once per element, recording mask, count, and first_idx.
            let p1_hdr = self.new_block();
            let p1_body = self.new_block();
            let p1_keep = self.new_block();
            let p1_is_first = self.new_block();
            let p1_not_first = self.new_block();
            let p1_step = self.new_block();
            let p1_done = self.new_block();

            let i1 = self.add_block_param(p1_hdr, idx_ty.clone());
            let mask1 = self.add_block_param(p1_hdr, mask_ty.clone());
            let cnt1 = self.add_block_param(p1_hdr, idx_ty.clone());
            let first1 = self.add_block_param(p1_hdr, idx_ty.clone());

            self.terminate(IrTerminator::Jump {
                target: p1_hdr,
                args: vec![zero, mask_init, zero, zero],
            });

            self.switch_to(p1_hdr);
            let c1_d = self.fresh_val();
            let c1 = self.emit(IrInst::Cmp {
                dst: c1_d,
                op: IrCmpOp::Lt,
                ty: idx_ty.clone(),
                lhs: i1,
                rhs: len_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond: c1,
                then_bb: p1_body,
                then_args: Vec::new(),
                else_bb: p1_done,
                else_args: Vec::new(),
            });

            self.switch_to(p1_body);
            let el1_d = self.fresh_val();
            let el1 = self.emit(IrInst::IndexRead {
                dst: el1_d,
                receiver: recv_v,
                recv_ty: recv_ty.clone(),
                index: i1,
                idx_ty: idx_ty.clone(),
                elem_ty: elem_ty.clone(),
            });
            let pred_d = self.fresh_val();
            let pred = self.emit(IrInst::CallIndirect {
                slot: None,
                mut_out: None,
                dst: pred_d,
                callee: func_v,
                callee_ty: func_ty,
                args: vec![el1],
                arg_tys: vec![elem_ty.clone()],
                ret_ty: IrType::Bool,
            });
            let next_mask_p = self.add_block_param(p1_step, mask_ty.clone());
            let next_cnt_p = self.add_block_param(p1_step, idx_ty.clone());
            let next_first_p = self.add_block_param(p1_step, idx_ty.clone());
            self.terminate(IrTerminator::BrIf {
                cond: pred,
                then_bb: p1_keep,
                then_args: Vec::new(),
                else_bb: p1_step,
                else_args: vec![mask1, cnt1, first1],
            });

            self.switch_to(p1_keep);
            let mask_upd = self.fresh_val();
            self.emit_raw(IrInst::IndexWrite {
                new_recv: mask_upd,
                receiver: mask1,
                recv_ty: mask_ty.clone(),
                index: i1,
                idx_ty: idx_ty.clone(),
                val: true_v,
                val_ty: IrType::Bool,
            });
            let cnt_is_zero_d = self.fresh_val();
            let cnt_is_zero = self.emit(IrInst::Cmp {
                dst: cnt_is_zero_d,
                op: IrCmpOp::Eq,
                ty: idx_ty.clone(),
                lhs: cnt1,
                rhs: zero,
            });
            let cnt_inc_d = self.fresh_val();
            let cnt_inc = self.emit(IrInst::Binary {
                dst: cnt_inc_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty.clone(),
                lhs: cnt1,
                rhs: one,
            });
            self.terminate(IrTerminator::BrIf {
                cond: cnt_is_zero,
                then_bb: p1_is_first,
                then_args: Vec::new(),
                else_bb: p1_not_first,
                else_args: Vec::new(),
            });

            self.switch_to(p1_is_first);
            self.terminate(IrTerminator::Jump {
                target: p1_step,
                args: vec![mask_upd, cnt_inc, i1],
            });

            self.switch_to(p1_not_first);
            self.terminate(IrTerminator::Jump {
                target: p1_step,
                args: vec![mask_upd, cnt_inc, first1],
            });

            self.switch_to(p1_step);
            let i1_next_d = self.fresh_val();
            let i1_next = self.emit(IrInst::Binary {
                dst: i1_next_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty.clone(),
                lhs: i1,
                rhs: one,
            });
            self.terminate(IrTerminator::Jump {
                target: p1_hdr,
                args: vec![i1_next, next_mask_p, next_cnt_p, next_first_p],
            });

            // Pass 2: if count == 0 return Array.empty(); else seed with arr[first1] and pack.
            self.switch_to(p1_done);
            let empty_bb = self.new_block();
            let pack_init_bb = self.new_block();
            let p2_hdr = self.new_block();
            let p2_body = self.new_block();
            let p2_write = self.new_block();
            let p2_step = self.new_block();
            let exit_bb = self.new_block();
            let exit_out = self.add_block_param(exit_bb, result_ty.clone());

            let none_kept_d = self.fresh_val();
            let none_kept = self.emit(IrInst::Cmp {
                dst: none_kept_d,
                op: IrCmpOp::Eq,
                ty: idx_ty.clone(),
                lhs: cnt1,
                rhs: zero,
            });
            self.terminate(IrTerminator::BrIf {
                cond: none_kept,
                then_bb: empty_bb,
                then_args: Vec::new(),
                else_bb: pack_init_bb,
                else_args: Vec::new(),
            });

            self.switch_to(empty_bb);
            let emp_d = self.fresh_val();
            let emp = self.emit(IrInst::CtorCall {
                dst: emp_d,
                op: CtorOp::DynArrayEmpty,
                args: Vec::new(),
                arg_tys: Vec::new(),
                ret_ty: result_ty.clone(),
            });
            self.terminate(IrTerminator::Jump {
                target: exit_bb,
                args: vec![emp],
            });

            self.switch_to(pack_init_bb);
            let first_val_d = self.fresh_val();
            let first_val = self.emit(IrInst::IndexRead {
                dst: first_val_d,
                receiver: recv_v,
                recv_ty: recv_ty.clone(),
                index: first1,
                idx_ty: idx_ty.clone(),
                elem_ty: elem_ty.clone(),
            });
            let out_init_d = self.fresh_val();
            let out_init = self.emit(IrInst::CtorCall {
                dst: out_init_d,
                op: CtorOp::DynArrayNew,
                args: vec![cnt1, first_val],
                arg_tys: vec![idx_ty.clone(), elem_ty.clone()],
                ret_ty: result_ty.clone(),
            });
            let start_i2_d = self.fresh_val();
            let start_i2 = self.emit(IrInst::Binary {
                dst: start_i2_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty.clone(),
                lhs: first1,
                rhs: one,
            });

            let i2 = self.add_block_param(p2_hdr, idx_ty.clone());
            let w2 = self.add_block_param(p2_hdr, idx_ty.clone());
            let out2 = self.add_block_param(p2_hdr, result_ty.clone());
            self.terminate(IrTerminator::Jump {
                target: p2_hdr,
                args: vec![start_i2, one, out_init],
            });

            self.switch_to(p2_hdr);
            let c2_d = self.fresh_val();
            let c2 = self.emit(IrInst::Cmp {
                dst: c2_d,
                op: IrCmpOp::Lt,
                ty: idx_ty.clone(),
                lhs: i2,
                rhs: len_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond: c2,
                then_bb: p2_body,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: vec![out2],
            });

            self.switch_to(p2_body);
            let kept_d = self.fresh_val();
            let kept = self.emit(IrInst::IndexRead {
                dst: kept_d,
                receiver: mask1,
                recv_ty: mask_ty,
                index: i2,
                idx_ty: idx_ty.clone(),
                elem_ty: IrType::Bool,
            });
            let next_w2_p = self.add_block_param(p2_step, idx_ty.clone());
            let next_out2_p = self.add_block_param(p2_step, result_ty.clone());
            self.terminate(IrTerminator::BrIf {
                cond: kept,
                then_bb: p2_write,
                then_args: Vec::new(),
                else_bb: p2_step,
                else_args: vec![w2, out2],
            });

            self.switch_to(p2_write);
            let el2_d = self.fresh_val();
            let el2 = self.emit(IrInst::IndexRead {
                dst: el2_d,
                receiver: recv_v,
                recv_ty: recv_ty.clone(),
                index: i2,
                idx_ty: idx_ty.clone(),
                elem_ty: elem_ty.clone(),
            });
            let out2_upd = self.fresh_val();
            self.emit_raw(IrInst::IndexWrite {
                new_recv: out2_upd,
                receiver: out2,
                recv_ty: result_ty.clone(),
                index: w2,
                idx_ty: idx_ty.clone(),
                val: el2,
                val_ty: elem_ty,
            });
            let w2_next_d = self.fresh_val();
            let w2_next = self.emit(IrInst::Binary {
                dst: w2_next_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty.clone(),
                lhs: w2,
                rhs: one,
            });
            self.terminate(IrTerminator::Jump {
                target: p2_step,
                args: vec![w2_next, out2_upd],
            });

            self.switch_to(p2_step);
            let i2_next_d = self.fresh_val();
            let i2_next = self.emit(IrInst::Binary {
                dst: i2_next_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty,
                lhs: i2,
                rhs: one,
            });
            self.terminate(IrTerminator::Jump {
                target: p2_hdr,
                args: vec![i2_next, next_w2_p, next_out2_p],
            });

            self.switch_to(exit_bb);
            return Some(exit_out);
        }

        if let IrType::Range(kind @ (RangeKind::HalfOpen | RangeKind::Inclusive), Some(_)) =
            &recv_ty
        {
            let inclusive = *kind == RangeKind::Inclusive;
            let idx_ty = IrType::Int(IntKind::Usize);
            let mask_ty = IrType::DynArray(Box::new(IrType::Bool));
            let start_d = self.fresh_val();
            let start_v = self.emit(IrInst::RangeStart {
                dst: start_d,
                range: recv_v,
                kind: *kind,
                elem_ty: elem_ty.clone(),
            });
            let end_d = self.fresh_val();
            let end_v = self.emit(IrInst::RangeEnd {
                dst: end_d,
                range: recv_v,
                kind: *kind,
                elem_ty: elem_ty.clone(),
            });

            let empty_bb = self.new_block();
            let non_empty_bb = self.new_block();
            let exit_bb = self.new_block();
            let exit_out = self.add_block_param(exit_bb, result_ty.clone());

            let enter_d = self.fresh_val();
            let enter = self.emit(IrInst::Cmp {
                dst: enter_d,
                op: if inclusive { IrCmpOp::Le } else { IrCmpOp::Lt },
                ty: elem_ty.clone(),
                lhs: start_v,
                rhs: end_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond: enter,
                then_bb: non_empty_bb,
                then_args: Vec::new(),
                else_bb: empty_bb,
                else_args: Vec::new(),
            });

            self.switch_to(empty_bb);
            let empty_d = self.fresh_val();
            let empty_arr = self.emit(IrInst::CtorCall {
                dst: empty_d,
                op: CtorOp::DynArrayEmpty,
                args: Vec::new(),
                arg_tys: Vec::new(),
                ret_ty: result_ty.clone(),
            });
            self.terminate(IrTerminator::Jump {
                target: exit_bb,
                args: vec![empty_arr],
            });

            self.switch_to(non_empty_bb);
            let len_v = self.emit_range_len_usize(start_v, end_v, &elem_ty, inclusive);
            let zero = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstUint {
                    dst: d,
                    ty: idx_ty.clone(),
                    val: 0,
                })
            };
            let idx_one = self.emit_int_one(&idx_ty);
            let elem_one = self.emit_int_one(&elem_ty);
            let false_v = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstBool { dst: d, val: false })
            };
            let true_v = {
                let d = self.fresh_val();
                self.emit(IrInst::ConstBool { dst: d, val: true })
            };
            let mask_init_d = self.fresh_val();
            let mask_init = self.emit(IrInst::CtorCall {
                dst: mask_init_d,
                op: CtorOp::DynArrayNew,
                args: vec![len_v, false_v],
                arg_tys: vec![idx_ty.clone(), IrType::Bool],
                ret_ty: mask_ty.clone(),
            });

            // Pass 1: evaluate `pred(cur)` once per element, building `mask`, `count`, and `first_val`.
            let p1_body = self.new_block();
            let p1_keep = self.new_block();
            let p1_is_first = self.new_block();
            let p1_not_first = self.new_block();
            let p1_after = self.new_block();
            let p1_inc = self.new_block();
            let p1_done = self.new_block();

            let i1 = self.add_block_param(p1_body, idx_ty.clone());
            let cur1 = self.add_block_param(p1_body, elem_ty.clone());
            let mask1 = self.add_block_param(p1_body, mask_ty.clone());
            let cnt1 = self.add_block_param(p1_body, idx_ty.clone());
            let first1 = self.add_block_param(p1_body, elem_ty.clone());

            let next_mask1_p = self.add_block_param(p1_after, mask_ty.clone());
            let next_cnt1_p = self.add_block_param(p1_after, idx_ty.clone());
            let next_first1_p = self.add_block_param(p1_after, elem_ty.clone());

            let final_mask = self.add_block_param(p1_done, mask_ty.clone());
            let final_cnt = self.add_block_param(p1_done, idx_ty.clone());
            let final_first = self.add_block_param(p1_done, elem_ty.clone());

            self.terminate(IrTerminator::Jump {
                target: p1_body,
                args: vec![zero, start_v, mask_init, zero, start_v],
            });

            self.switch_to(p1_body);
            let keep_d = self.fresh_val();
            let keep = self.emit(IrInst::CallIndirect {
                slot: None,
                mut_out: None,
                dst: keep_d,
                callee: func_v,
                callee_ty: func_ty,
                args: vec![cur1],
                arg_tys: vec![elem_ty.clone()],
                ret_ty: IrType::Bool,
            });
            self.terminate(IrTerminator::BrIf {
                cond: keep,
                then_bb: p1_keep,
                then_args: Vec::new(),
                else_bb: p1_after,
                else_args: vec![mask1, cnt1, first1],
            });

            self.switch_to(p1_keep);
            let mask_upd = self.fresh_val();
            self.emit_raw(IrInst::IndexWrite {
                new_recv: mask_upd,
                receiver: mask1,
                recv_ty: mask_ty.clone(),
                index: i1,
                idx_ty: idx_ty.clone(),
                val: true_v,
                val_ty: IrType::Bool,
            });
            let cnt_inc_d = self.fresh_val();
            let cnt_inc = self.emit(IrInst::Binary {
                dst: cnt_inc_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty.clone(),
                lhs: cnt1,
                rhs: idx_one,
            });
            let is_zero_d = self.fresh_val();
            let is_zero = self.emit(IrInst::Cmp {
                dst: is_zero_d,
                op: IrCmpOp::Eq,
                ty: idx_ty.clone(),
                lhs: cnt1,
                rhs: zero,
            });
            self.terminate(IrTerminator::BrIf {
                cond: is_zero,
                then_bb: p1_is_first,
                then_args: Vec::new(),
                else_bb: p1_not_first,
                else_args: Vec::new(),
            });

            self.switch_to(p1_is_first);
            self.terminate(IrTerminator::Jump {
                target: p1_after,
                args: vec![mask_upd, cnt_inc, cur1],
            });

            self.switch_to(p1_not_first);
            self.terminate(IrTerminator::Jump {
                target: p1_after,
                args: vec![mask_upd, cnt_inc, first1],
            });

            self.switch_to(p1_after);
            let i1_next_d = self.fresh_val();
            let i1_next = self.emit(IrInst::Binary {
                dst: i1_next_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty.clone(),
                lhs: i1,
                rhs: idx_one,
            });
            let p1_cont_d = self.fresh_val();
            let p1_cont = self.emit(IrInst::Cmp {
                dst: p1_cont_d,
                op: IrCmpOp::Lt,
                ty: idx_ty.clone(),
                lhs: i1_next,
                rhs: len_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond: p1_cont,
                then_bb: p1_inc,
                then_args: Vec::new(),
                else_bb: p1_done,
                else_args: vec![next_mask1_p, next_cnt1_p, next_first1_p],
            });

            self.switch_to(p1_inc);
            let cur1_next_d = self.fresh_val();
            let cur1_next = self.emit(IrInst::Binary {
                dst: cur1_next_d,
                op: IrBinOp::Add,
                checked: false,
                ty: elem_ty.clone(),
                lhs: cur1,
                rhs: elem_one,
            });
            self.terminate(IrTerminator::Jump {
                target: p1_body,
                args: vec![i1_next, cur1_next, next_mask1_p, next_cnt1_p, next_first1_p],
            });

            // Pass 2: if `final_cnt == 0` return empty; else allocate `Array.new(final_cnt, final_first)` and pack.
            self.switch_to(p1_done);
            let p2_init_bb = self.new_block();
            let none_kept_d = self.fresh_val();
            let none_kept = self.emit(IrInst::Cmp {
                dst: none_kept_d,
                op: IrCmpOp::Eq,
                ty: idx_ty.clone(),
                lhs: final_cnt,
                rhs: zero,
            });
            self.terminate(IrTerminator::BrIf {
                cond: none_kept,
                then_bb: empty_bb,
                then_args: Vec::new(),
                else_bb: p2_init_bb,
                else_args: Vec::new(),
            });

            self.switch_to(p2_init_bb);
            let out_init_d = self.fresh_val();
            let out_init = self.emit(IrInst::CtorCall {
                dst: out_init_d,
                op: CtorOp::DynArrayNew,
                args: vec![final_cnt, final_first],
                arg_tys: vec![idx_ty.clone(), elem_ty.clone()],
                ret_ty: result_ty.clone(),
            });

            let p2_body = self.new_block();
            let p2_write = self.new_block();
            let p2_after = self.new_block();
            let p2_inc = self.new_block();
            let i2 = self.add_block_param(p2_body, idx_ty.clone());
            let cur2 = self.add_block_param(p2_body, elem_ty.clone());
            let w2 = self.add_block_param(p2_body, idx_ty.clone());
            let out2 = self.add_block_param(p2_body, result_ty.clone());
            let next_w2_p = self.add_block_param(p2_after, idx_ty.clone());
            let next_out2_p = self.add_block_param(p2_after, result_ty.clone());

            self.terminate(IrTerminator::Jump {
                target: p2_body,
                args: vec![zero, start_v, zero, out_init],
            });

            self.switch_to(p2_body);
            let m2_d = self.fresh_val();
            let m2 = self.emit(IrInst::IndexRead {
                dst: m2_d,
                receiver: final_mask,
                recv_ty: mask_ty,
                index: i2,
                idx_ty: idx_ty.clone(),
                elem_ty: IrType::Bool,
            });
            self.terminate(IrTerminator::BrIf {
                cond: m2,
                then_bb: p2_write,
                then_args: Vec::new(),
                else_bb: p2_after,
                else_args: vec![w2, out2],
            });

            self.switch_to(p2_write);
            let out2_upd = self.fresh_val();
            self.emit_raw(IrInst::IndexWrite {
                new_recv: out2_upd,
                receiver: out2,
                recv_ty: result_ty.clone(),
                index: w2,
                idx_ty: idx_ty.clone(),
                val: cur2,
                val_ty: elem_ty.clone(),
            });
            let w2_next_d = self.fresh_val();
            let w2_next = self.emit(IrInst::Binary {
                dst: w2_next_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty.clone(),
                lhs: w2,
                rhs: idx_one,
            });
            self.terminate(IrTerminator::Jump {
                target: p2_after,
                args: vec![w2_next, out2_upd],
            });

            self.switch_to(p2_after);
            let i2_next_d = self.fresh_val();
            let i2_next = self.emit(IrInst::Binary {
                dst: i2_next_d,
                op: IrBinOp::Add,
                checked: false,
                ty: idx_ty.clone(),
                lhs: i2,
                rhs: idx_one,
            });
            let p2_cont_d = self.fresh_val();
            let p2_cont = self.emit(IrInst::Cmp {
                dst: p2_cont_d,
                op: IrCmpOp::Lt,
                ty: idx_ty,
                lhs: i2_next,
                rhs: len_v,
            });
            self.terminate(IrTerminator::BrIf {
                cond: p2_cont,
                then_bb: p2_inc,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: vec![next_out2_p],
            });

            self.switch_to(p2_inc);
            let cur2_next_d = self.fresh_val();
            let cur2_next = self.emit(IrInst::Binary {
                dst: cur2_next_d,
                op: IrBinOp::Add,
                checked: false,
                ty: elem_ty,
                lhs: cur2,
                rhs: elem_one,
            });
            self.terminate(IrTerminator::Jump {
                target: p2_body,
                args: vec![i2_next, cur2_next, next_w2_p, next_out2_p],
            });

            self.switch_to(exit_bb);
            return Some(exit_out);
        }

        let empty_d = self.fresh_val();
        Some(self.emit(IrInst::CtorCall {
            dst: empty_d,
            op: CtorOp::DynArrayEmpty,
            args: Vec::new(),
            arg_tys: Vec::new(),
            ret_ty: result_ty.clone(),
        }))
    }

    /// Lowers `.fold(init, f)` on `[T; N]`, `Array[T]`, or bounded `Range[T]` -> `Acc`.
    ///
    /// Threads the accumulator SSA value through the loop header and returns the final
    /// accumulator from the exit block (with overflow-safe handling for inclusive ranges).
    fn lower_collection_fold(
        &mut self,
        receiver: &HirExpr,
        init: &HirExpr,
        func: &HirExpr,
        result_ty: &IrType,
    ) -> Option<ValueId> {
        let recv_ty = lower_type(&receiver.ty);
        let func_ty = lower_type(&func.ty);
        let recv_v = self.lower_expr(receiver)?;
        let init_v = self.lower_expr(init)?;
        let func_v = self.lower_expr(func)?;

        if let IrType::Range(kind @ (RangeKind::HalfOpen | RangeKind::Inclusive), Some(elem_ty)) =
            &recv_ty
        {
            let elem_ty = (**elem_ty).clone();
            let inclusive = *kind == RangeKind::Inclusive;
            let start_d = self.fresh_val();
            let start_v = self.emit(IrInst::RangeStart {
                dst: start_d,
                range: recv_v,
                kind: *kind,
                elem_ty: elem_ty.clone(),
            });
            let end_d = self.fresh_val();
            let end_v = self.emit(IrInst::RangeEnd {
                dst: end_d,
                range: recv_v,
                kind: *kind,
                elem_ty: elem_ty.clone(),
            });
            let one = self.emit_int_one(&elem_ty);

            if !inclusive {
                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                let cur_p = self.add_block_param(hdr_bb, elem_ty.clone());
                let acc_p = self.add_block_param(hdr_bb, result_ty.clone());
                self.terminate(IrTerminator::Jump {
                    target: hdr_bb,
                    args: vec![start_v, init_v],
                });

                self.switch_to(hdr_bb);
                let cond_d = self.fresh_val();
                let cond = self.emit(IrInst::Cmp {
                    dst: cond_d,
                    op: IrCmpOp::Lt,
                    ty: elem_ty.clone(),
                    lhs: cur_p,
                    rhs: end_v,
                });
                self.terminate(IrTerminator::BrIf {
                    cond,
                    then_bb: body_bb,
                    then_args: Vec::new(),
                    else_bb: exit_bb,
                    else_args: Vec::new(),
                });

                self.switch_to(body_bb);
                let next_acc_d = self.fresh_val();
                let next_acc = self.emit(IrInst::CallIndirect {
                    slot: None,
                    mut_out: None,
                    dst: next_acc_d,
                    callee: func_v,
                    callee_ty: func_ty,
                    args: vec![acc_p, cur_p],
                    arg_tys: vec![result_ty.clone(), elem_ty.clone()],
                    ret_ty: result_ty.clone(),
                });
                let nc_d = self.fresh_val();
                let next_cur = self.emit(IrInst::Binary {
                    dst: nc_d,
                    op: IrBinOp::Add,
                    ty: elem_ty,
                    lhs: cur_p,
                    rhs: one,
                    checked: false,
                });
                self.terminate(IrTerminator::Jump {
                    target: hdr_bb,
                    args: vec![next_cur, next_acc],
                });

                self.switch_to(exit_bb);
                return Some(acc_p);
            } else {
                let body_bb = self.new_block();
                let step_bb = self.new_block();
                let exit_bb = self.new_block();
                let cur_p = self.add_block_param(body_bb, elem_ty.clone());
                let acc_p = self.add_block_param(body_bb, result_ty.clone());
                let exit_acc = self.add_block_param(exit_bb, result_ty.clone());

                let enter_d = self.fresh_val();
                let enter = self.emit(IrInst::Cmp {
                    dst: enter_d,
                    op: IrCmpOp::Le,
                    ty: elem_ty.clone(),
                    lhs: start_v,
                    rhs: end_v,
                });
                self.terminate(IrTerminator::BrIf {
                    cond: enter,
                    then_bb: body_bb,
                    then_args: vec![start_v, init_v],
                    else_bb: exit_bb,
                    else_args: vec![init_v],
                });

                self.switch_to(body_bb);
                let next_acc_d = self.fresh_val();
                let next_acc = self.emit(IrInst::CallIndirect {
                    slot: None,
                    mut_out: None,
                    dst: next_acc_d,
                    callee: func_v,
                    callee_ty: func_ty,
                    args: vec![acc_p, cur_p],
                    arg_tys: vec![result_ty.clone(), elem_ty.clone()],
                    ret_ty: result_ty.clone(),
                });
                let done_d = self.fresh_val();
                let at_end = self.emit(IrInst::Cmp {
                    dst: done_d,
                    op: IrCmpOp::Eq,
                    ty: elem_ty.clone(),
                    lhs: cur_p,
                    rhs: end_v,
                });
                self.terminate(IrTerminator::BrIf {
                    cond: at_end,
                    then_bb: exit_bb,
                    then_args: vec![next_acc],
                    else_bb: step_bb,
                    else_args: Vec::new(),
                });

                self.switch_to(step_bb);
                let nc_d = self.fresh_val();
                let next_cur = self.emit(IrInst::Binary {
                    dst: nc_d,
                    op: IrBinOp::Add,
                    ty: elem_ty,
                    lhs: cur_p,
                    rhs: one,
                    checked: false,
                });
                self.terminate(IrTerminator::Jump {
                    target: body_bb,
                    args: vec![next_cur, next_acc],
                });

                self.switch_to(exit_bb);
                return Some(exit_acc);
            }
        }

        let idx_ty = IrType::Int(IntKind::Usize);
        let (elem_ty, len_v) = match &recv_ty {
            IrType::Array(e, n) => {
                let d = self.fresh_val();
                let lv = self.emit(IrInst::ConstUint {
                    dst: d,
                    ty: idx_ty.clone(),
                    val: *n as u128,
                });
                ((**e).clone(), lv)
            }
            IrType::DynArray(e) => {
                let d = self.fresh_val();
                let lv = self.emit(IrInst::ReadMethod {
                    dst: d,
                    op: ReadMethodOp::DynArrayLen,
                    receiver: recv_v,
                    recv_ty: recv_ty.clone(),
                    args: Vec::new(),
                    arg_tys: Vec::new(),
                    ret_ty: idx_ty.clone(),
                });
                ((**e).clone(), lv)
            }
            _ => return Some(init_v),
        };
        let zero = {
            let d = self.fresh_val();
            self.emit(IrInst::ConstUint {
                dst: d,
                ty: idx_ty.clone(),
                val: 0,
            })
        };
        let one = self.emit_int_one(&idx_ty);

        let hdr_bb = self.new_block();
        let body_bb = self.new_block();
        let exit_bb = self.new_block();
        let i_p = self.add_block_param(hdr_bb, idx_ty.clone());
        let acc_p = self.add_block_param(hdr_bb, result_ty.clone());

        self.terminate(IrTerminator::Jump {
            target: hdr_bb,
            args: vec![zero, init_v],
        });

        self.switch_to(hdr_bb);
        let cond_d = self.fresh_val();
        let cond = self.emit(IrInst::Cmp {
            dst: cond_d,
            op: IrCmpOp::Lt,
            ty: idx_ty.clone(),
            lhs: i_p,
            rhs: len_v,
        });
        self.terminate(IrTerminator::BrIf {
            cond,
            then_bb: body_bb,
            then_args: Vec::new(),
            else_bb: exit_bb,
            else_args: Vec::new(),
        });

        self.switch_to(body_bb);
        let elem_d = self.fresh_val();
        let elem = self.emit(IrInst::IndexRead {
            dst: elem_d,
            receiver: recv_v,
            recv_ty,
            index: i_p,
            idx_ty: idx_ty.clone(),
            elem_ty: elem_ty.clone(),
        });
        let next_acc_d = self.fresh_val();
        let next_acc = self.emit(IrInst::CallIndirect {
            slot: None,
            mut_out: None,
            dst: next_acc_d,
            callee: func_v,
            callee_ty: func_ty,
            args: vec![acc_p, elem],
            arg_tys: vec![result_ty.clone(), elem_ty],
            ret_ty: result_ty.clone(),
        });
        let ni_d = self.fresh_val();
        let next_i = self.emit(IrInst::Binary {
            dst: ni_d,
            op: IrBinOp::Add,
            ty: idx_ty,
            lhs: i_p,
            rhs: one,
            checked: false,
        });
        self.terminate(IrTerminator::Jump {
            target: hdr_bb,
            args: vec![next_i, next_acc],
        });

        self.switch_to(exit_bb);
        Some(acc_p)
    }
}

/// Returns the sorted list of locals present in `before` whose SSA [`ValueId`] changed in
/// either `env_a` or `env_b`.
fn diff_mutated_locals(
    before: &HashMap<LocalId, ValueId>,
    env_a: &HashMap<LocalId, ValueId>,
    env_b: &HashMap<LocalId, ValueId>,
) -> Vec<LocalId> {
    let mut mutated: Vec<LocalId> = before
        .iter()
        .filter_map(|(&id, &prev)| {
            if env_a.get(&id) != Some(&prev) || env_b.get(&id) != Some(&prev) {
                Some(id)
            } else {
                None
            }
        })
        .collect();
    mutated.sort_by_key(|id| id.0);
    mutated
}

/// Collects every distinct `(LocalId, IrType)` bound by `pat` in traversal order.
///
/// For `Or` patterns, inspects only the first alternative since type checking guarantees all
/// alternatives bind the same set of locals with identical types.
fn collect_pattern_bindings(pat: &HirPattern, out: &mut Vec<(LocalId, IrType)>) {
    match &pat.kind {
        HirPatternKind::Binding { id, narrow_to, .. } => {
            let ty = narrow_to
                .as_ref()
                .map(lower_type)
                .unwrap_or_else(|| lower_type(&pat.ty));
            if !out.iter().any(|(bid, _)| bid == id) {
                out.push((*id, ty));
            }
        }
        HirPatternKind::Some(inner) | HirPatternKind::NominalWrap(inner) => {
            collect_pattern_bindings(inner, out);
        }
        HirPatternKind::Tag { args, .. } | HirPatternKind::Tuple(args) => {
            for a in args {
                collect_pattern_bindings(a, out);
            }
        }
        HirPatternKind::Record { fields } => {
            for (_, _, fpat) in fields {
                collect_pattern_bindings(fpat, out);
            }
        }
        HirPatternKind::Array { elems, rest } => {
            for e in elems {
                collect_pattern_bindings(e, out);
            }
            if let Some((rid, _, rty)) = rest
                && !out.iter().any(|(bid, _)| bid == rid)
            {
                out.push((*rid, lower_type(rty)));
            }
        }
        HirPatternKind::Or(alts) => {
            if let Some(first) = alts.first() {
                collect_pattern_bindings(first, out);
            }
        }
        _ => {}
    }
}

/// Recursively records all [`LocalId`]s mutated within `block` (via assignment, field/index
/// mutation, `mut` method/call arguments, or nested expressions).
fn collect_assigned_in_block(block: &HirBlock, out: &mut BTreeSet<LocalId>) {
    for stmt in &block.stmts {
        match stmt {
            HirStmt::Let { value, .. } | HirStmt::LetPat { value, .. } => {
                collect_assigned_in_expr(value, out)
            }
            HirStmt::Assign { id, value, .. } => {
                out.insert(*id);
                collect_assigned_in_expr(value, out);
            }
            HirStmt::FieldAssign {
                target_id,
                path,
                value,
                ..
            } => {
                out.insert(*target_id);
                for step in path {
                    if let HirFieldStep::Index { index, .. } = step {
                        collect_assigned_in_expr(index, out);
                    }
                }
                collect_assigned_in_expr(value, out);
            }
            HirStmt::IndexAssign {
                target_id,
                index,
                value,
                ..
            } => {
                out.insert(*target_id);
                collect_assigned_in_expr(index, out);
                collect_assigned_in_expr(value, out);
            }
            HirStmt::While { cond, body, .. } => {
                collect_assigned_in_expr(cond, out);
                collect_assigned_in_block(body, out);
            }
            HirStmt::WhileLet {
                scrutinee, body, ..
            } => {
                collect_assigned_in_expr(scrutinee, out);
                collect_assigned_in_block(body, out);
            }
            HirStmt::ForRange {
                start, end, body, ..
            } => {
                collect_assigned_in_expr(start, out);
                collect_assigned_in_expr(end, out);
                collect_assigned_in_block(body, out);
            }
            HirStmt::ForCollection { iter, body, .. } => {
                collect_assigned_in_expr(iter, out);
                collect_assigned_in_block(body, out);
            }
            HirStmt::Expr(e) => collect_assigned_in_expr(e, out),
        }
    }
    if let Some(tail) = &block.tail {
        collect_assigned_in_expr(tail, out);
    }
}

/// Recursively records all [`LocalId`]s mutated within `expr` into `out`.
///
/// Used to determine the minimal set of outer locals that must be threaded as SSA block
/// parameters across loop headers, `if`/`match` merges, and guarded `match` arms.
fn collect_assigned_in_expr(expr: &HirExpr, out: &mut BTreeSet<LocalId>) {
    match &expr.kind {
        HirExprKind::Unary { expr: e, .. }
        | HirExprKind::Widen { expr: e, .. }
        | HirExprKind::TruncCast { expr: e, .. }
        | HirExprKind::TryCast { expr: e, .. }
        | HirExprKind::MakeSome(e)
        | HirExprKind::UnwrapNullable(e)
        | HirExprKind::WidenVariant { expr: e }
        | HirExprKind::TupleIndex { receiver: e, .. }
        | HirExprKind::WrapNominal(e)
        | HirExprKind::UnwrapNominal(e)
        | HirExprKind::ToStr(e)
        | HirExprKind::Hash(e)
        | HirExprKind::FieldAccess { receiver: e, .. }
        | HirExprKind::Try { scrutinee: e, .. }
        | HirExprKind::TestingFail { msg: e }
        | HirExprKind::TestingExpectExit {
            expected_code: e, ..
        } => collect_assigned_in_expr(e, out),

        HirExprKind::OptChain {
            scrutinee,
            some_expr,
            ..
        } => {
            collect_assigned_in_expr(scrutinee, out);
            collect_assigned_in_expr(some_expr, out);
        }

        HirExprKind::Binary { lhs, rhs, .. }
        | HirExprKind::Coalesce { lhs, rhs }
        | HirExprKind::StrConcat { lhs, rhs }
        | HirExprKind::Index {
            receiver: lhs,
            index: rhs,
        }
        | HirExprKind::TestingAssertEq {
            actual: lhs,
            expected: rhs,
            ..
        } => {
            collect_assigned_in_expr(lhs, out);
            collect_assigned_in_expr(rhs, out);
        }
        HirExprKind::MakeRange { start, end, .. } => {
            if let Some(s) = start {
                collect_assigned_in_expr(s, out);
            }
            if let Some(e) = end {
                collect_assigned_in_expr(e, out);
            }
        }
        HirExprKind::MakeVariant { payloads, .. } => {
            for p in payloads {
                collect_assigned_in_expr(p, out);
            }
        }
        HirExprKind::MakeRecord { fields } => {
            for (_, f) in fields {
                collect_assigned_in_expr(f, out);
            }
        }
        HirExprKind::RecordUpdate { base, updates } => {
            collect_assigned_in_expr(base, out);
            for (_, _, u) in updates {
                collect_assigned_in_expr(u, out);
            }
        }
        HirExprKind::MakeTuple(elems)
        | HirExprKind::MakeArray(elems)
        | HirExprKind::MakeClosure {
            captures: elems, ..
        } => {
            for e in elems {
                collect_assigned_in_expr(e, out);
            }
        }
        HirExprKind::MakeArrayRepeat { elem, .. } => collect_assigned_in_expr(elem, out),
        HirExprKind::CallIndirect {
            callee,
            args,
            mut_local,
            ..
        } => {
            if let Some(id) = mut_local {
                out.insert(*id);
            }
            collect_assigned_in_expr(callee, out);
            for a in args {
                collect_assigned_in_expr(a, out);
            }
        }
        HirExprKind::CollectionMap { receiver, func }
        | HirExprKind::CollectionFilter { receiver, func } => {
            collect_assigned_in_expr(receiver, out);
            collect_assigned_in_expr(func, out);
        }
        HirExprKind::CollectionFold {
            receiver,
            init,
            func,
        } => {
            collect_assigned_in_expr(receiver, out);
            collect_assigned_in_expr(init, out);
            collect_assigned_in_expr(func, out);
        }
        HirExprKind::TestingAssert { cond, msg } => {
            collect_assigned_in_expr(cond, out);
            if let Some(m) = msg {
                collect_assigned_in_expr(m, out);
            }
        }
        HirExprKind::TestingRcStats { body } | HirExprKind::TestingAssertNoLeaks { body } => {
            collect_assigned_in_block(body, out);
        }
        HirExprKind::Call { args, .. } => {
            for a in args {
                if let Some(lid) = a.mut_local {
                    out.insert(lid);
                }
                collect_assigned_in_expr(&a.expr, out);
            }
        }
        HirExprKind::CallIntrinsic { args, .. } | HirExprKind::CtorCall { args, .. } => {
            for a in args {
                collect_assigned_in_expr(a, out);
            }
        }
        HirExprKind::MethodCall { receiver, args, .. } => {
            collect_assigned_in_expr(receiver, out);
            for a in args {
                collect_assigned_in_expr(a, out);
            }
        }
        HirExprKind::MutMethodCall {
            target_id,
            args,
            place,
            ..
        } => {
            if let Some(p) = place {
                collect_assigned_in_expr(p, out);
            }
            out.insert(*target_id);
            for a in args {
                collect_assigned_in_expr(a, out);
            }
        }
        HirExprKind::Block(b) | HirExprKind::Loop { body: b } => collect_assigned_in_block(b, out),
        HirExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            collect_assigned_in_expr(cond, out);
            collect_assigned_in_block(then_block, out);
            if let Some(el) = else_branch {
                collect_assigned_in_expr(el, out);
            }
        }
        HirExprKind::MatchChecked {
            scrutinee,
            ok_body,
            overflow_body,
            ..
        } => {
            collect_assigned_in_expr(scrutinee, out);
            collect_assigned_in_expr(ok_body, out);
            collect_assigned_in_expr(overflow_body, out);
        }
        HirExprKind::MatchVariant {
            scrutinee,
            arms,
            default_arm,
        } => {
            collect_assigned_in_expr(scrutinee, out);
            for a in arms {
                collect_assigned_in_expr(&a.body, out);
            }
            if let Some((_, b)) = default_arm {
                collect_assigned_in_expr(b, out);
            }
        }
        HirExprKind::MatchNullable {
            scrutinee,
            null_body,
            some_body,
            ..
        } => {
            collect_assigned_in_expr(scrutinee, out);
            collect_assigned_in_expr(null_body, out);
            collect_assigned_in_expr(some_body, out);
        }
        HirExprKind::MatchScalar {
            scrutinee,
            arms,
            default_arm,
        } => {
            collect_assigned_in_expr(scrutinee, out);
            for a in arms {
                collect_assigned_in_expr(&a.literal, out);
                collect_assigned_in_expr(&a.body, out);
            }
            if let Some((_, b)) = default_arm {
                collect_assigned_in_expr(b, out);
            }
        }
        HirExprKind::Match { scrutinee, arms } => {
            collect_assigned_in_expr(scrutinee, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_assigned_in_expr(g, out);
                }
                collect_assigned_in_expr(&a.body, out);
            }
        }
        HirExprKind::Break { value } | HirExprKind::Return { value } => {
            if let Some(v) = value {
                collect_assigned_in_expr(v, out);
            }
        }
        _ => {}
    }
}

/// Removes basic blocks unreachable from entry block `0` and densely renumbers the surviving
/// blocks and all terminator jump targets to match their indices in the returned vector.
fn prune_and_renumber_blocks(blocks: Vec<IrBlock>) -> Vec<IrBlock> {
    if blocks.is_empty() {
        return blocks;
    }
    let mut reachable = vec![false; blocks.len()];
    let mut worklist = vec![0usize];
    reachable[0] = true;
    while let Some(idx) = worklist.pop() {
        for succ in blocks[idx].terminator.successors() {
            let s = succ.0 as usize;
            if s < blocks.len() && !reachable[s] {
                reachable[s] = true;
                worklist.push(s);
            }
        }
    }

    let mut remap: HashMap<BlockId, BlockId> = HashMap::new();
    let mut kept = Vec::new();
    for (old_idx, bb) in blocks.into_iter().enumerate() {
        if reachable[old_idx] {
            let new_id = BlockId(kept.len() as u32);
            remap.insert(BlockId(old_idx as u32), new_id);
            kept.push(bb);
        }
    }

    for bb in &mut kept {
        bb.id = remap[&bb.id];
        match &mut bb.terminator {
            IrTerminator::Jump { target, .. } => *target = remap[target],
            IrTerminator::BrIf {
                then_bb, else_bb, ..
            } => {
                *then_bb = remap[then_bb];
                *else_bb = remap[else_bb];
            }
            IrTerminator::Return { .. } | IrTerminator::Unreachable => {}
        }
    }

    kept
}
