//! HIR -> Stage 4 Perceus SSA Block-Parameter IR lowering.
//!
//! Guarantees:
//! - Strictly left-to-right operand and argument evaluation order (LANGUAGE.md §2.2).
//! - Short-circuiting `and` / `or` via CFG `br_if` branches.
//! - Pure SSA construction for `mut` bindings using explicit typed block parameters at `if`/`match`
//!   merges and loop headers (zero PHI nodes, zero unnecessary stack allocas).

use crate::ir::*;
use bf_hir::*;
use std::collections::{BTreeSet, HashMap};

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

/// Lowers a concrete Typed HIR program into verified Perceus SSA IR.
pub fn lower_program(hir: &HirProgram, opts: LowerOptions) -> IrModule {
    let mut string_table = Vec::new();
    let mut string_intern: HashMap<String, StringId> = HashMap::new();
    let mut functions = Vec::with_capacity(hir.functions.len());

    for f in &hir.functions {
        let ir_fn = lower_function(f, &mut string_table, &mut string_intern, opts);
        functions.push(ir_fn);
    }

    IrModule {
        functions,
        main_fn: hir.main_fn.map(|id| id.0 as usize),
        string_table,
    }
}

pub fn lower_type(ty: &HirType) -> IrType {
    match ty {
        HirType::Int(k) => IrType::Int(*k),
        HirType::Float(k) => IrType::Float(*k),
        HirType::Bool => IrType::Bool,
        HirType::Char => IrType::Char,
        HirType::Str => IrType::Str,
        HirType::Unit => IrType::Unit,
        HirType::Never => IrType::Never,
        HirType::CheckedOverflow(inner) => IrType::CheckedOverflow(Box::new(lower_type(inner))),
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
    loops: Vec<LoopTarget>,
    fn_ret_ty: IrType,
    string_table: &'a mut Vec<String>,
    string_intern: &'a mut HashMap<String, StringId>,
    opts: LowerOptions,
}

fn lower_function(
    f: &HirFunction,
    string_table: &mut Vec<String>,
    string_intern: &mut HashMap<String, StringId>,
    opts: LowerOptions,
) -> IrFunction {
    let ret_ty = lower_type(&f.ret_ty);
    let mut builder = FnBuilder {
        next_val: 0,
        blocks: Vec::new(),
        cur_bb: 0,
        terminated: false,
        env: HashMap::new(),
        local_tys: HashMap::new(),
        loops: Vec::new(),
        fn_ret_ty: ret_ty.clone(),
        string_table,
        string_intern,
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
        ir_params.push(IrParam {
            value: v,
            mode: ParamMode::Borrowed,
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
        builder.terminate(IrTerminator::Return { val: ret });
    }

    // Compact away any dead blocks that were allocated (e.g., an unreachable loop exit block)
    // and renumber BlockIds contiguously starting from bb0.
    let blocks = prune_and_renumber_blocks(builder.blocks);

    IrFunction {
        name: f.name.clone(),
        params: ir_params,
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
        let dst = inst.dst();
        self.blocks[self.cur_bb].insts.push(inst);
        dst
    }

    fn terminate(&mut self, term: IrTerminator) {
        if !self.terminated {
            self.blocks[self.cur_bb].terminator = term;
            self.terminated = true;
        }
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

                // Header block: bind mutated locals to header block parameters.
                self.switch_to(header_bb);
                for &id in &mutated_locals {
                    let ty = self.local_tys[&id].clone();
                    let pv = self.add_block_param(header_bb, ty);
                    self.env.insert(id, pv);
                }

                // Exit block receives the mutated locals on loop termination.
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
            HirStmt::Expr(e) => {
                let _ = self.lower_expr(e);
            }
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
            HirExprKind::UnitLit => Some(self.emit_unit()),
            HirExprKind::Local(id, _) => Some(self.env[id]),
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
                // Short-circuiting `and` / `or` lowered directly to CFG `br_if`.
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
                for a in args {
                    arg_vals.push(self.lower_expr(a)?);
                }
                let dst = self.fresh_val();
                let res = self.emit(IrInst::Call {
                    dst,
                    callee_idx: callee.0 as usize,
                    callee_name: callee_name.clone(),
                    args: arg_vals,
                    ret_ty: ty.clone(),
                });
                if ty == IrType::Never {
                    self.terminate(IrTerminator::Unreachable);
                    None
                } else {
                    Some(res)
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
                self.terminate(IrTerminator::Return { val: rv });
                None
            }
        }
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

        // Evaluate RHS path
        self.switch_to(rhs_bb);
        self.env = env_before.clone();
        let rhs_val = self.lower_expr(rhs);
        let rhs_end_bb = (!self.terminated).then_some(self.cur_bb);
        let rhs_env = self.env.clone();

        // Short-circuit constant path
        self.switch_to(short_bb);
        self.env = env_before.clone();
        let dst_const = self.fresh_val();
        let short_val = self.emit(IrInst::ConstBool {
            dst: dst_const,
            val: !is_and,
        });
        let short_end_bb = self.cur_bb;

        // Collect outer locals mutated on the RHS path.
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
            // Exhaustive Bool match without explicit default: unreachable fallthrough.
            self.terminate(IrTerminator::Unreachable);
        }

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
            HirStmt::While { cond, body, .. } => {
                collect_assigned_in_expr(cond, out);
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
        | HirExprKind::TryCast { expr: e, .. } => collect_assigned_in_expr(e, out),
        HirExprKind::Binary { lhs, rhs, .. } => {
            collect_assigned_in_expr(lhs, out);
            collect_assigned_in_expr(rhs, out);
        }
        HirExprKind::Call { args, .. } | HirExprKind::CallIntrinsic { args, .. } => {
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

/// Removes unreachable blocks (starting from `bb0`) and renumbers remaining blocks contiguously
/// so the pretty-printed IR and Cranelift backend stay compact and deterministic.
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
