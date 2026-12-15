//! HIR -> Stage 4 Perceus SSA Block-Parameter IR lowering (`pre-rc`).
//!
//! Guarantees:
//! - Strictly left-to-right operand and argument evaluation order (`LANGUAGE.md §2.2`).
//! - Short-circuiting `and` / `or` and `??` via CFG `br_if` branches.
//! - Pure SSA construction for `mut` bindings using explicit typed block parameters at `if`/`match`
//!   merges and loop headers (zero PHI nodes).
//! - Multi-value Cranelift returns for in-out `mut` function parameters (`LANGUAGE.md §3.6 & §8.4`).
//! - Overflow-safe inclusive `for i in a..=b` loops and CoW snapshot `for x in vec/bytes` loops.

use crate::ir::*;
use bf_hir::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Options controlling IR lowering (e.g., checked vs wrapping integer arithmetic).
#[derive(Debug, Clone, Copy)]
pub struct LowerOptions {
    pub checked_overflow: bool,
}

impl Default for LowerOptions {
    fn default() -> Self {
        Self {
            checked_overflow: true,
        }
    }
}

/// Lowers a concrete Typed HIR program into Stage 4 `pre-rc` Perceus SSA IR.
pub fn lower_program_pre_rc(hir: &HirProgram, opts: LowerOptions) -> IrModule {
    let mut string_table = Vec::new();
    let mut string_intern: HashMap<String, StringId> = HashMap::new();
    let mut bytes_table = Vec::new();
    let mut bytes_intern: HashMap<Vec<u8>, BytesId> = HashMap::new();
    let mut functions = Vec::with_capacity(hir.functions.len() + hir.expect_exit_thunks.len());

    // Precompute every user function's `mut` parameter indices/types so calls can allocate
    // matching `mut_outs` SSA return values.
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
            &fn_mut_param_tys,
            &mut string_table,
            &mut string_intern,
            &mut bytes_table,
            &mut bytes_intern,
            opts,
        );
        functions.push(ir_fn);
    }

    let mut expect_exit_thunks = Vec::with_capacity(hir.expect_exit_thunks.len());
    for t in &hir.expect_exit_thunks {
        let idx = functions.len();
        let ir_fn = lower_function(
            t,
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
        functions,
        main_fn: hir.main_fn.map(|id| id.0 as usize),
        expect_exit_thunks,
        string_table,
        bytes_table,
    }
}

pub fn lower_type(ty: &HirType) -> IrType {
    match ty {
        HirType::Int(k) => IrType::Int(*k),
        HirType::Float(k) => IrType::Float(*k),
        HirType::Bool => IrType::Bool,
        HirType::Char => IrType::Char,
        HirType::Str => IrType::Str,
        HirType::Bytes => IrType::Bytes,
        HirType::Vec(elem) => IrType::Vec(Box::new(lower_type(elem))),
        HirType::Map(k, v) => IrType::Map(Box::new(lower_type(k)), Box::new(lower_type(v))),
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
                m.insert(k.clone(), v.as_ref().map(lower_type));
            }
            IrType::Variant(m)
        }
    }
}

struct LoopTarget {
    continue_bb: BlockId,
    break_bb: BlockId,
    mutated_locals: Vec<LocalId>,
    result_ty: IrType,
    exit_reached: bool,
}

struct FnBuilder<'a> {
    next_val: u32,
    blocks: Vec<IrBlock>,
    cur_bb: usize,
    terminated: bool,
    env: HashMap<LocalId, ValueId>,
    local_tys: HashMap<LocalId, IrType>,
    mut_param_locals: Vec<LocalId>,
    loops: Vec<LoopTarget>,
    fn_ret_ty: IrType,
    fn_mut_param_tys: &'a [Vec<IrType>],
    string_table: &'a mut Vec<String>,
    string_intern: &'a mut HashMap<String, StringId>,
    bytes_table: &'a mut Vec<Vec<u8>>,
    bytes_intern: &'a mut HashMap<Vec<u8>, BytesId>,
    opts: LowerOptions,
}

fn lower_function(
    f: &HirFunction,
    fn_mut_param_tys: &[Vec<IrType>],
    string_table: &mut Vec<String>,
    string_intern: &mut HashMap<String, StringId>,
    bytes_table: &mut Vec<Vec<u8>>,
    bytes_intern: &mut HashMap<Vec<u8>, BytesId>,
    opts: LowerOptions,
) -> IrFunction {
    let ret_ty = lower_type(&f.ret_ty);
    let mut mut_param_indices = Vec::new();
    let mut mut_param_locals = Vec::new();
    for (i, p) in f.params.iter().enumerate() {
        if p.is_mut {
            mut_param_indices.push(i);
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
        fn_mut_param_tys,
        string_table,
        string_intern,
        bytes_table,
        bytes_intern,
        opts,
    };

    let entry = builder.new_block();
    builder.cur_bb = entry.0 as usize;

    let mut ir_params = Vec::with_capacity(f.params.len());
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
        name: f.name.clone(),
        params: ir_params,
        mut_param_indices,
        ret_ty,
        is_effectful: f.is_effectful,
        effects: f.effects.clone(),
        blocks,
    }
}

impl<'a> FnBuilder<'a> {
    fn fresh_val(&mut self) -> ValueId {
        let id = ValueId(self.next_val);
        self.next_val += 1;
        id
    }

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

    fn add_block_param(&mut self, bb: BlockId, ty: IrType) -> ValueId {
        let v = self.fresh_val();
        self.blocks[bb.0 as usize].params.push((v, ty));
        v
    }

    fn switch_to(&mut self, bb: BlockId) {
        self.cur_bb = bb.0 as usize;
        self.terminated = false;
    }

    fn emit(&mut self, inst: IrInst) -> ValueId {
        let dst = inst.defs()[0].0;
        self.blocks[self.cur_bb].insts.push(inst);
        dst
    }

    fn emit_raw(&mut self, inst: IrInst) {
        self.blocks[self.cur_bb].insts.push(inst);
    }

    fn terminate(&mut self, term: IrTerminator) {
        if !self.terminated {
            self.blocks[self.cur_bb].terminator = term;
            self.terminated = true;
        }
    }

    fn current_mut_outs(&self) -> Vec<ValueId> {
        self.mut_param_locals
            .iter()
            .map(|id| self.env[id])
            .collect()
    }

    fn intern_string(&mut self, s: &str) -> StringId {
        if let Some(&id) = self.string_intern.get(s) {
            return id;
        }
        let id = StringId(self.string_table.len() as u32);
        self.string_table.push(s.to_string());
        self.string_intern.insert(s.to_string(), id);
        id
    }

    fn intern_bytes(&mut self, b: &[u8]) -> BytesId {
        if let Some(&id) = self.bytes_intern.get(b) {
            return id;
        }
        let id = BytesId(self.bytes_table.len() as u32);
        self.bytes_table.push(b.to_vec());
        self.bytes_intern.insert(b.to_vec(), id);
        id
    }

    fn emit_unit(&mut self) -> ValueId {
        let dst = self.fresh_val();
        self.emit(IrInst::ConstUnit { dst })
    }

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
            HirStmt::Assign { id, value, .. } => {
                if let Some(v) = self.lower_expr(value) {
                    self.env.insert(*id, v);
                }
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
                    IrType::Vec(_) | IrType::Bytes => {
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

    /// Lowers `for item in vec/bytes` via CoW snapshot iteration (`LANGUAGE.md §3.1`):
    /// holds an immutable SSA handle `snap_v` across the loop so mutating the original collection
    /// binding inside the loop triggers CoW while the loop iterates the original snapshot.
    fn lower_for_collection_snapshot(
        &mut self,
        var_id: LocalId,
        elem_ty: IrType,
        snap_v: ValueId,
        coll_ty: IrType,
        body: &HirBlock,
    ) {
        let len_op = match coll_ty {
            IrType::Vec(_) => ReadMethodOp::VecLen,
            IrType::Bytes => ReadMethodOp::BytesLen,
            _ => unreachable!(),
        };
        let len_dst = self.fresh_val();
        let len_v = self.emit(IrInst::ReadMethod {
            dst: len_dst,
            op: len_op,
            receiver: snap_v,
            recv_ty: coll_ty.clone(),
            args: Vec::new(),
            arg_tys: Vec::new(),
            ret_ty: IrType::Int(IntKind::Usize),
        });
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
            HirExprKind::MakeVariant { tag, payload } => {
                let p_val = match payload {
                    Some(p) => {
                        let pty = lower_type(&p.ty);
                        let pv = self.lower_expr(p)?;
                        Some((pv, pty))
                    }
                    None => None,
                };
                let tag_idx = ty.variant_tag_index(tag).unwrap_or(0);
                let dst = self.fresh_val();
                Some(self.emit(IrInst::MakeVariant {
                    dst,
                    ty,
                    tag_idx,
                    payload: p_val,
                }))
            }
            HirExprKind::WidenVariant { expr: inner } => {
                let src_ty = lower_type(&inner.ty);
                let src_v = self.lower_expr(inner)?;
                self.lower_widen_variant(src_v, &src_ty, &ty)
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
            HirExprKind::FieldAccess { receiver, field } => {
                let recv_ty = lower_type(&receiver.ty);
                let rv = self.lower_expr(receiver)?;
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
                target_id,
                target_ty,
                op,
                args,
                ..
            } => {
                let recv_ty = lower_type(target_ty);
                let mut arg_vals = Vec::with_capacity(args.len());
                let mut arg_tys = Vec::with_capacity(args.len());
                for a in args {
                    arg_tys.push(lower_type(&a.ty));
                    arg_vals.push(self.lower_expr(a)?);
                }
                // `RawVal.write(new_val)` lowers to `AllocBox` + rebind `target_id` so Perceus RC
                // inserts `Drop(old)` right before `AllocBox`, and the FBIP pass pairs them into
                // `DropReuse(old)` + `AllocReuse(%tok, new_val)`!
                if *op == MutMethodOp::RawValWrite {
                    let elem_ty = match &recv_ty {
                        IrType::RawVal(e) => (**e).clone(),
                        _ => arg_tys[0].clone(),
                    };
                    let new_cell = self.fresh_val();
                    self.emit(IrInst::AllocBox {
                        dst: new_cell,
                        elem_ty,
                        val: arg_vals[0],
                    });
                    self.env.insert(*target_id, new_cell);
                    return Some(self.emit_unit());
                }
                let cur_recv = self.env[target_id];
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
                self.env.insert(*target_id, new_recv);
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
                for a in args {
                    arg_vals.push(self.lower_expr(&a.expr)?);
                    if let Some(lid) = a.mut_local {
                        mut_targets.push(lid);
                    }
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
                for (lid, (new_val, _)) in mut_targets.into_iter().zip(mut_outs) {
                    self.env.insert(lid, new_val);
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
                let mv = self.fresh_val();
                let ok_var = self.emit(IrInst::MakeVariant {
                    dst: mv,
                    ty: dst_ty.clone(),
                    tag_idx: ok_idx,
                    payload: Some((payload, (**inner).clone())),
                });
                self.terminate(IrTerminator::Jump {
                    target: merge_bb,
                    args: vec![ok_var],
                });

                self.switch_to(ov_bb);
                let ov_idx = dst_ty.variant_tag_index("Overflow").unwrap_or(1);
                let mv2 = self.fresh_val();
                let ov_var = self.emit(IrInst::MakeVariant {
                    dst: mv2,
                    ty: dst_ty.clone(),
                    tag_idx: ov_idx,
                    payload: None,
                });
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
                for (src_idx, (tag_name, payload_ty_opt)) in src_arms.iter().enumerate() {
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
                    let p_opt = payload_ty_opt.as_ref().map(|pty| {
                        let p_dst = self.fresh_val();
                        let pv = self.emit(IrInst::VariantPayload {
                            dst: p_dst,
                            variant_ty: src_ty.clone(),
                            tag_idx: src_idx as u8,
                            payload_ty: pty.clone(),
                            val: src_v,
                        });
                        (pv, pty.clone())
                    });
                    let mv = self.fresh_val();
                    let widened = self.emit(IrInst::MakeVariant {
                        dst: mv,
                        ty: dst_ty.clone(),
                        tag_idx: dst_idx,
                        payload: p_opt,
                    });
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

    /// Lowers postfix `expr?` on `[#Ok(T) | ..r]` (or `CheckedOverflow(T)`):
    /// unwraps `#Ok(v)` into the continuation block and returns any other tag early.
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
                        let mv = self.fresh_val();
                        self.emit(IrInst::MakeVariant {
                            dst: mv,
                            ty: ret_ty.clone(),
                            tag_idx: ov_idx,
                            payload: None,
                        })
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
                    for (src_idx, (tag_name, payload_opt)) in src_arms.iter().enumerate() {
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
                        let p_opt = payload_opt.as_ref().map(|pty| {
                            let p_dst = self.fresh_val();
                            let pv = self.emit(IrInst::VariantPayload {
                                dst: p_dst,
                                variant_ty: src_ty.clone(),
                                tag_idx: src_idx as u8,
                                payload_ty: pty.clone(),
                                val: scrut_v,
                            });
                            (pv, pty.clone())
                        });
                        let dst_idx = ret_ty.variant_tag_index(tag_name).unwrap_or(0);
                        let mv = self.fresh_val();
                        let fwd_val = self.emit(IrInst::MakeVariant {
                            dst: mv,
                            ty: ret_ty.clone(),
                            tag_idx: dst_idx,
                            payload: p_opt,
                        });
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
                if ok_ty.has_runtime_repr() {
                    let p_dst = self.fresh_val();
                    Some(self.emit(IrInst::VariantPayload {
                        dst: p_dst,
                        variant_ty: src_ty.clone(),
                        tag_idx: ok_idx,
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
}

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

fn collect_assigned_in_block(block: &HirBlock, out: &mut BTreeSet<LocalId>) {
    for stmt in &block.stmts {
        match stmt {
            HirStmt::Let { value, .. } => collect_assigned_in_expr(value, out),
            HirStmt::Assign { id, value, .. } => {
                out.insert(*id);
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

fn collect_assigned_in_expr(expr: &HirExpr, out: &mut BTreeSet<LocalId>) {
    match &expr.kind {
        HirExprKind::Unary { expr: e, .. }
        | HirExprKind::Widen { expr: e, .. }
        | HirExprKind::TruncCast { expr: e, .. }
        | HirExprKind::TryCast { expr: e, .. }
        | HirExprKind::MakeSome(e)
        | HirExprKind::WidenVariant { expr: e }
        | HirExprKind::ToStr(e)
        | HirExprKind::Hash(e)
        | HirExprKind::FieldAccess { receiver: e, .. }
        | HirExprKind::Try { scrutinee: e, .. }
        | HirExprKind::TestingFail { msg: e }
        | HirExprKind::TestingExpectExit {
            expected_code: e, ..
        } => collect_assigned_in_expr(e, out),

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
        HirExprKind::MakeVariant { payload, .. } => {
            if let Some(p) = payload {
                collect_assigned_in_expr(p, out);
            }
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
            target_id, args, ..
        } => {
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
        HirExprKind::Break { value } | HirExprKind::Return { value } => {
            if let Some(v) = value {
                collect_assigned_in_expr(v, out);
            }
        }
        _ => {}
    }
}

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
