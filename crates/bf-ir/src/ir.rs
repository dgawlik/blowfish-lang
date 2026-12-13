//! Stage 4 Custom Perceus SSA Block-Parameter IR data structures.
//!
//! Aligns 1:1 with LANGUAGE.md §8.3: basic blocks carry typed block parameters (no PHI nodes),
//! parameters carry explicit `owned`/`borrowed` ownership modes, and values are strictly SSA.

use bf_hir::{EffectSet, FloatKind, IntKind, Intrinsic};
use serde::Serialize;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct ValueId(pub u32);

impl fmt::Display for ValueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%v{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct BlockId(pub u32);

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct StringId(pub u32);

/// Perceus parameter ownership mode (LANGUAGE.md §8.3).
/// Scalars default to `Borrowed` in Sprint 1; Sprint 2 runs full heap borrow inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum ParamMode {
    Owned,
    Borrowed,
}

impl fmt::Display for ParamMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParamMode::Owned => f.write_str("owned"),
            ParamMode::Borrowed => f.write_str("borrowed"),
        }
    }
}

/// Concrete SSA value types in Perceus IR.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum IrType {
    Int(IntKind),
    Float(FloatKind),
    Bool,
    Char,
    /// Immutable static `.rodata` string handle in Sprint 1 (upgraded to Perceus RC `Str` in Sprint 2).
    Str,
    Unit,
    Never,
    /// Multi-field checked downcast result `[#Ok(T) | #Overflow]`.
    CheckedOverflow(Box<IrType>),
}

impl IrType {
    pub fn is_int(&self) -> bool {
        matches!(self, IrType::Int(_))
    }

    pub fn is_float(&self) -> bool {
        matches!(self, IrType::Float(_))
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, IrType::Int(_) | IrType::Float(_))
    }

    /// Returns true if this type carries a runtime value (as opposed to zero-sized `Unit`/`Never`).
    pub fn has_runtime_repr(&self) -> bool {
        !matches!(self, IrType::Unit | IrType::Never)
    }
}

impl fmt::Display for IrType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IrType::Int(k) => write!(f, "{k}"),
            IrType::Float(k) => write!(f, "{k}"),
            IrType::Bool => f.write_str("bool"),
            IrType::Char => f.write_str("char"),
            IrType::Str => f.write_str("str"),
            IrType::Unit => f.write_str("unit"),
            IrType::Never => f.write_str("never"),
            IrType::CheckedOverflow(inner) => write!(f, "checked<{inner}>"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrUnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum IrCmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrParam {
    pub value: ValueId,
    pub mode: ParamMode,
    pub ty: IrType,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrModule {
    pub functions: Vec<IrFunction>,
    pub main_fn: Option<usize>,
    pub string_table: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrFunction {
    pub name: String,
    pub params: Vec<IrParam>,
    pub ret_ty: IrType,
    pub is_effectful: bool,
    pub effects: EffectSet,
    pub blocks: Vec<IrBlock>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IrBlock {
    pub id: BlockId,
    pub params: Vec<(ValueId, IrType)>,
    pub insts: Vec<IrInst>,
    pub terminator: IrTerminator,
}

#[derive(Debug, Clone, Serialize)]
pub enum IrInst {
    ConstInt {
        dst: ValueId,
        ty: IrType,
        val: i128,
    },
    ConstUint {
        dst: ValueId,
        ty: IrType,
        val: u128,
    },
    ConstFloat {
        dst: ValueId,
        ty: IrType,
        val: f64,
    },
    ConstBool {
        dst: ValueId,
        val: bool,
    },
    ConstChar {
        dst: ValueId,
        val: char,
    },
    ConstStr {
        dst: ValueId,
        str_id: StringId,
    },
    ConstUnit {
        dst: ValueId,
    },
    Unary {
        dst: ValueId,
        op: IrUnaryOp,
        ty: IrType,
        operand: ValueId,
        checked: bool,
    },
    Binary {
        dst: ValueId,
        op: IrBinOp,
        ty: IrType,
        lhs: ValueId,
        rhs: ValueId,
        checked: bool,
    },
    Cmp {
        dst: ValueId,
        op: IrCmpOp,
        ty: IrType,
        lhs: ValueId,
        rhs: ValueId,
    },
    Widen {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    TruncCast {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    TryCast {
        dst: ValueId,
        from_ty: IrType,
        to_ty: IrType,
        val: ValueId,
    },
    /// Extracts the `Bool` tag from a `CheckedOverflow(T)` value (`true` = `#Ok`, `false` = `#Overflow`).
    CheckedIsOk {
        dst: ValueId,
        val: ValueId,
    },
    /// Extracts the inner `T` payload from a `CheckedOverflow(T)` value (valid when `CheckedIsOk` is true).
    CheckedUnwrap {
        dst: ValueId,
        inner_ty: IrType,
        val: ValueId,
    },
    Call {
        dst: ValueId,
        callee_idx: usize,
        callee_name: String,
        args: Vec<ValueId>,
        ret_ty: IrType,
    },
    CallIntrinsic {
        dst: ValueId,
        intrinsic: Intrinsic,
        args: Vec<ValueId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
}

impl IrInst {
    pub fn dst(&self) -> ValueId {
        match self {
            IrInst::ConstInt { dst, .. }
            | IrInst::ConstUint { dst, .. }
            | IrInst::ConstFloat { dst, .. }
            | IrInst::ConstBool { dst, .. }
            | IrInst::ConstChar { dst, .. }
            | IrInst::ConstStr { dst, .. }
            | IrInst::ConstUnit { dst }
            | IrInst::Unary { dst, .. }
            | IrInst::Binary { dst, .. }
            | IrInst::Cmp { dst, .. }
            | IrInst::Widen { dst, .. }
            | IrInst::TruncCast { dst, .. }
            | IrInst::TryCast { dst, .. }
            | IrInst::CheckedIsOk { dst, .. }
            | IrInst::CheckedUnwrap { dst, .. }
            | IrInst::Call { dst, .. }
            | IrInst::CallIntrinsic { dst, .. } => *dst,
        }
    }

    pub fn result_ty(&self) -> IrType {
        match self {
            IrInst::ConstInt { ty, .. }
            | IrInst::ConstUint { ty, .. }
            | IrInst::ConstFloat { ty, .. }
            | IrInst::Unary { ty, .. }
            | IrInst::Binary { ty, .. } => ty.clone(),
            IrInst::ConstBool { .. } | IrInst::Cmp { .. } | IrInst::CheckedIsOk { .. } => {
                IrType::Bool
            }
            IrInst::ConstChar { .. } => IrType::Char,
            IrInst::ConstStr { .. } => IrType::Str,
            IrInst::ConstUnit { .. } => IrType::Unit,
            IrInst::Widen { to_ty, .. } | IrInst::TruncCast { to_ty, .. } => to_ty.clone(),
            IrInst::TryCast { to_ty, .. } => IrType::CheckedOverflow(Box::new(to_ty.clone())),
            IrInst::CheckedUnwrap { inner_ty, .. } => inner_ty.clone(),
            IrInst::Call { ret_ty, .. } | IrInst::CallIntrinsic { ret_ty, .. } => ret_ty.clone(),
        }
    }

    pub fn used_values(&self) -> Vec<ValueId> {
        match self {
            IrInst::ConstInt { .. }
            | IrInst::ConstUint { .. }
            | IrInst::ConstFloat { .. }
            | IrInst::ConstBool { .. }
            | IrInst::ConstChar { .. }
            | IrInst::ConstStr { .. }
            | IrInst::ConstUnit { .. } => Vec::new(),
            IrInst::Unary { operand, .. } => vec![*operand],
            IrInst::Binary { lhs, rhs, .. } | IrInst::Cmp { lhs, rhs, .. } => vec![*lhs, *rhs],
            IrInst::Widen { val, .. }
            | IrInst::TruncCast { val, .. }
            | IrInst::TryCast { val, .. }
            | IrInst::CheckedIsOk { val, .. }
            | IrInst::CheckedUnwrap { val, .. } => vec![*val],
            IrInst::Call { args, .. } | IrInst::CallIntrinsic { args, .. } => args.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub enum IrTerminator {
    Jump {
        target: BlockId,
        args: Vec<ValueId>,
    },
    BrIf {
        cond: ValueId,
        then_bb: BlockId,
        then_args: Vec<ValueId>,
        else_bb: BlockId,
        else_args: Vec<ValueId>,
    },
    Return {
        val: Option<ValueId>,
    },
    Unreachable,
}

impl IrTerminator {
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            IrTerminator::Jump { target, .. } => vec![*target],
            IrTerminator::BrIf {
                then_bb, else_bb, ..
            } => vec![*then_bb, *else_bb],
            IrTerminator::Return { .. } | IrTerminator::Unreachable => Vec::new(),
        }
    }

    pub fn used_values(&self) -> Vec<ValueId> {
        match self {
            IrTerminator::Jump { args, .. } => args.clone(),
            IrTerminator::BrIf {
                cond,
                then_args,
                else_args,
                ..
            } => {
                let mut v = Vec::with_capacity(1 + then_args.len() + else_args.len());
                v.push(*cond);
                v.extend_from_slice(then_args);
                v.extend_from_slice(else_args);
                v
            }
            IrTerminator::Return { val } => val.into_iter().copied().collect(),
            IrTerminator::Unreachable => Vec::new(),
        }
    }
}

/// Per-function IR & Perceus RC telemetry emitted by `bf dump perceus --json` (RUNTIME.md §6.2).
#[derive(Debug, Clone, Default, Serialize)]
pub struct PerceusFnStats {
    pub block_count: usize,
    pub inst_count: usize,
    pub dup_count: usize,
    pub drop_count: usize,
    pub fbip_reuse_count: usize,
    pub weak_op_count: usize,
    pub mark_shared_count: usize,
}

impl IrFunction {
    pub fn stats(&self) -> PerceusFnStats {
        let inst_count: usize = self.blocks.iter().map(|b| b.insts.len()).sum();
        PerceusFnStats {
            block_count: self.blocks.len(),
            inst_count,
            dup_count: 0,
            drop_count: 0,
            fbip_reuse_count: 0,
            weak_op_count: 0,
            mark_shared_count: 0,
        }
    }
}
